# Pindah Agent: Alur dan Manajemen Konteks

Dokumen ini menggambarkan alur yang **benar-benar berjalan** di kode saat ini,
bukan rancangan. Setiap klaim di bawah bisa ditelusuri ke fungsi yang disebut.

Ringkasnya ada tiga jalur berbeda:

| Jalur | Artinya | History dibawa? | Bentuk konteks |
| --- | --- | --- | --- |
| **A. Pindah agent** | `set_conversation_acp_agent` | Ya | handoff (`summary` atau verbatim) |
| **B. Ambil sesi agent** | `session/list` lalu `session/load` | Tidak (agent sudah punya) | tidak ada, agent replay sendiri |
| **C. Turn biasa** | `send_message` pada chat yang sudah terikat | Ya | handoff **dikirim ulang** (lihat §5) |

---

## 1. Peta komponen

```
┌─────────────────────────────────────────────────────────────────────┐
│ Desktop / Web UI                                                    │
│  AgentPicker.tsx            AgentSessionPicker.tsx                  │
│  "pilih agent"              "lanjutkan sesi agent"                  │
└───────────┬──────────────────────────┬──────────────────────────────┘
            │ set_conversation_        │ list_agent_sessions
            │ acp_agent                │ attach_agent_session
┌───────────▼──────────────────────────▼──────────────────────────────┐
│ HTTP API  crates/mcp-chat-server/src/api/acp.rs                     │
│   set_conversation_acp_agent → engine.set_conversation_agent        │
│   list_agent_sessions        → acp::list_sessions                   │
│   attach_agent_session       → engine.attach_conversation_session   │
└───────────┬──────────────────────────┬──────────────────────────────┘
            │                          │
┌───────────▼──────────────────────────▼──────────────────────────────┐
│ ChatEngine  crates/mcp-chat-core/src/agent/mod.rs                   │
│   set_conversation_agent          (baris 380)                       │
│   attach_conversation_session     (baris 445)                       │
│   open_acp_session_in_background  (baris 532)                       │
│   run_acp_turn                    (baris 1026)                     │
│   build_handoff                   (baris 625)                       │
│   summarize_for_handoff           (baris 738)                       │
└───────────┬──────────────────────────┬──────────────────────────────┘
            │                          │
┌───────────▼──────────────────────────▼──────────────────────────────┐
│ AcpManager (cap 4 sesi)      AcpSession (1 proses agent)            │
│  take / get / close          pump: JSON-RPC + replay drain          │
└─────────────────────────────────────────────────────────────────────┘
```

---

## 2. Jalur A — Pindah agent (yang dipakai AgentPicker)

```
User memilih agent lain
        │
        ▼
set_conversation_agent(id, slug)
        │
        ├─ in_flight(id)? ── ya ──▶ ERROR "Stop the current turn before changing the agent."
        │
        ├─ slug kosong?  ── ya ──▶ unbind: acp = NULL, close_acp_session()
        │                          (turn berikutnya kembali ke LLM bawaan)
        │
        ├─ agent ada & enabled? ── tidak ──▶ ERROR
        │
        ├─ close_acp_session(id)          ← proses agent lama dimatikan
        │
        ├─ conversations::set_acp(id, slug, session_id = NULL)
        │     ⚠ ini MENGHAPUS acp_session_id lama
        │
        ├─ emit ConversationUpdated        ← UI langsung berubah, tidak menunggu
        │
        └─ open_acp_session_in_background(id, agent_id)   [tokio::spawn]
                │
                ├─ workspace_root_for_conversation(id)
                ├─ ensure_session(..., Attach::New)
                │     └─ AcpManager.open → spawn proses → session/new
                │           └─ set_acp_session_id(id, sid_baru)
                ├─ put_events(...)        ← event pump dipasang
                └─ emit ConversationUpdated
```

**Poin penting:** `set_conversation_agent` menyelesaikan binding **tanpa**
menunggu proses agent siap. `session/new` untuk Antigravity butuh ~1.5–2.4 detik.
Artinya ada jendela waktu di mana chat sudah menunjuk agent baru tetapi sesinya
belum ada. `send_message` di jendela itu akan memanggil `ensure_session` lagi
(cache miss) dan menunggu — bukan error, tapi menambah latensi.

### 2.1 Konteks yang dibawa saat pindah

`session/new` tidak tahu apa-apa. Maka pada turn pertama setelah pindah,
`run_acp_turn` menyiapkan `handoff`:

```
run_acp_turn(id, slug)
        │
        ├─ history = messages::list_for_conversation(id)
        ├─ last_user = pesan user terakhir
        ├─ earlier = history[..len-1]          ← semua sebelum pesan yang dikirim
        │
        └─ build_handoff(id, earlier)
                │
                ├─ budget = setting acp.handoff_tokens (default 45_000)
                │            × CHARS_PER_TOKEN (4) = 180_000 karakter
                │
                ├─ plan = plan_handoff(earlier, budget)
                │     │
                │     ├─ ada part "summary" (hasil /compact)?
                │     │     → summary_text = itu, recent_start = setelah marker
                │     │
                │     ├─ summary_text + recent masih muat budget?
                │     │     → needs_summary = false        ⟹ VERBATIM
                │     │
                │     └─ tidak muat
                │           → needs_summary = true         ⟹ SUMMARY
                │             (reserve min(12_000, available/2))
                │
                ├─ VERBATIM:  transcript_for_handoff(earlier[tail_start..], tail_budget)
                │
                └─ SUMMARY:   summarize_for_handoff(id, earlier)  ← SELURUH earlier
                        │
                        ├─ potong dari DEPAN sampai muat ¾ context_window model
                        │     (pesan terbaru yang dipertahankan)
                        ├─ build_messages(older) + HANDOFF_INSTRUCTION
                        ├─ complete(...)  ← satu panggilan LLM penuh
                        └─ hasil: Markdown 8 bagian
                              ## Objective / Requirements / Decisions /
                              ## Completed / Active / Blockers / Next move /
                              ## Relevant files and commands
```

Lalu `acp_turn::run_turn` membungkusnya:

```
fresh = !active.handle.resumed()
  │
  ├─ fresh = true  dan handoff tidak kosong
  │     prompt = handoff_block(handoff) + "\n\n" + prompt_user
  │              ↑ dibungkus <previous_conversation> ... </previous_conversation>
  │
  └─ fresh = false
        prompt = prompt_user saja        ← handoff DIBUANG
```

---

## 3. Jalur B — Ambil sesi agent yang sudah ada (AgentSessionPicker)

Ini **bukan** pindah agent. Ini menautkan chat ke sesi yang sudah dibuat agent,
termasuk yang dibuat di luar Jarvis.

```
Buka picker
   │
   ├─ list_acp_agents_for_chat()          ← daftar agent
   ├─ list_agent_sessions(agent_id)       ← READ-ONLY
   │     │
   │     ├─ spawn proses agent (cwd = HOME, bukan workspace chat)
   │     ├─ initialize → session/list (butuh capability list)
   │     ├─ kembalikan { sessionId, cwd, title, updatedAt }
   │     └─ tutup proses              ← slot manager selalu dilepas
   │
   └─ user memilih satu sesi
         │
         ▼
attach_conversation_session(id, slug, session_id, cwd)
         │
         ├─ in_flight? → ERROR
         ├─ cwd harus absolut → ERROR kalau tidak
         ├─ close_acp_session(id)
         ├─ ensure_session_at(..., Attach::Load(session_id), cwd = cwd SESI)
         │     │
         │     ├─ session/load → agent memutar ulang transkrip
         │     ├─ pump men-drain replay itu (settle_replay, 3 dtk max)
         │     └─ simpan di handle.replayed
         │
         ├─ assert handle.acp_session_id == session_id   ← kalau beda: ERROR + close
         ├─ conversations::set_acp(id, slug, session_id)
         │
         ├─ take_replayed() → import_transcript()
         │     ├─ kalau chat SUDAH punya pesan → SKIP (tidak dobel)
         │     └─ kalau kosong → tulis transkrip hasil replay ke DB
         │
         └─ emit ConversationUpdated
```

**Perbedaan penting dengan Jalur A:**

- `cwd` di sini adalah **direktori sesi itu sendiri**, bukan workspace chat.
  OpenCode menolak `load` dengan cwd berbeda; Antigravity menerimanya tapi
  memindahkan sesi. Jadi cwd tidak pernah ditulis ulang.
- Tidak ada handoff. History datang dari agent lewat `session/load`.
- `Attach::Load` **tidak punya fallback**. Gagal berarti gagal (`Resume` punya
  fallback ke sesi baru, `Load` sengaja tidak).
- Blocking: pemanggil menunggu sampai load berhasil, baru UI berubah.

---

## 4. Siklus hidup sesi (menentukan kapan konteks hilang)

```
        session/new atau session/load
                 │
                 ▼
        ┌────────────────────┐
        │  AcpSession hidup  │◀──── dipakai ulang tiap turn
        │  (1 proses agent)  │      (take() di manager)
        └────────┬───────────┘
                 │
       ditutup kalau salah satu:
                 │
   ┌─────────────┼──────────────────────────────┐
   │             │                              │
pindah agent  workspace     proses agent mati /  aplikasi
(§2)          berubah       crash (alive=false)   ditutup
   │             │                              │
   └─────────────┴──────────────┬───────────────┘
                                ▼
                     set_acp_session_id("") / hilang
                     turn berikutnya = session baru + handoff
```

`MAX_ACTIVE_SESSIONS = 4`. Melewati itu: `"At most 4 ACP sessions can run at
once. Close one first."` Sesi yang prosesnya mati dibersihkan otomatis saat
`take()` / `get()` / `count()`.

---

## 5. ⚠ Temuan: handoff dikirim ulang pada setiap turn

Bagian ini bukan rancangan — ini perilaku yang teramati.

`fresh = !active.handle.resumed()`. Nilai `resumed` hanya `true` kalau sesi
dibuka lewat `Attach::Resume` atau `Attach::Load`. Sesi yang dibuka lewat
`Attach::New` — yaitu **setiap chat baru dan setiap pindah agent** — selalu
`resumed = false`, dan nilainya tidak pernah berubah selama sesi hidup.

Akibatnya `fresh` tetap `true` untuk seluruh umur sesi. Handoff dibangun ulang
tiap turn dan **ditempelkan lagi** ke prompt, padahal agent sudah punya history
itu di konteksnya.

Bukti dari DB agent (percakapan 2 turn, satu sesi, `sid` sama):

```
step 0  "Turn one. Reply OK."
step 2  "You are taking over this conversation from another agent. ...
         <previous_conversation>
         User: Turn one. Reply OK.

         Assistant: OK
         </previous_conversation>

         Turn two."
```

Handoff berisi turn 1 muncul di prompt turn 2. Efeknya:

- token terbuang tiap turn (handoff bisa 180.000 karakter);
- history terduplikasi di mata agent: satu versi asli, satu di dalam blok
  `<previous_conversation>`;
- pada percakapan panjang, handoff turn ke-N berisi hampir seluruh percakapan,
  lalu diringkas **setiap turn** — biaya LLM ekstra per turn, bukan sekali.

Yang **bukan** masalah: baris `ACP handoff built` di log muncul tiap turn karena
logging-nya di `build_handoff`, bukan indikator pengiriman.

---

## 6. Semua parameter yang mengatur konteks

| Parameter | Nilai sekarang | Diatur di | Catatan |
| --- | --- | --- | --- |
| `acp.handoff_tokens` | 45.000 (DB, menimpa konstanta) | settings | × 4 = 180.000 karakter |
| `HANDOFF_DEFAULT_TOKENS` | 45.000 | `agent/mod.rs:90` | hanya default |
| `CHARS_PER_TOKEN` | 4 | `agent/mod.rs:93` | estimasi kasar |
| `HANDOFF_SUMMARY_RESERVE` | 12.000 | `context.rs:577` | dibatasi `min(…, available/2)` |
| input summariser | ¾ × `context_window` | `agent/mod.rs` | dipotong dari depan |
| `MAX_ACTIVE_SESSIONS` | 4 | `acp/manager.rs:21` | batas proses agent |
| replay drain | 150 ms tenang, 3 dtk max | `acp/session.rs` | `settle_replay` |

Batas 45.000 token berasal dari pengukuran: Antigravity menerima ~188.972 byte
lalu memotong dari belakang — pesan terbaru hilang. 180.000 karakter memberi
ruang aman di bawah itu.

---

## 7. Ringkasan alur dalam satu gambar

```
                        ┌──────────────────────────┐
                        │  Chat (conversation)     │
                        │  acp_agent, acp_session  │
                        └────────────┬─────────────┘
                                     │
        ┌────────────────────────────┼────────────────────────────┐
        │                            │                            │
   [A] pindah agent            [B] ambil sesi               [C] turn biasa
        │                            │                            │
   set_conversation_           list_agent_sessions          send_message
   acp_agent                        │                            │
        │                       session/list (read-only)          │
   close sesi lama                   │                            │
        │                       attach_agent_session                │
   set acp = slug                    │                            │
   session = NULL               session/load                       │
        │                       + import replay                    │
   spawn + session/new               │                            │
        │                       set acp = slug + sid               │
   set acp_session_id                │                            │
        │                            │                            │
        └────────────┬───────────────┴────────────────────────────┘
                     │
              turn pertama / berikutnya
                     │
              build_handoff(earlier)
                     │
        ┌────────────┴────────────┐
        │                         │
   muat budget?              tidak muat
        │                         │
   VERBATIM                  SUMMARY (LLM penuh)
   transcript_for_            summarize_for_handoff
   handoff                    ≤ ¾ window, potong dari depan
        │                         │
        └────────────┬────────────┘
                     │
              handoff_block()
              <previous_conversation>…</previous_conversation>
                     │
              ⚠ ditempel tiap turn (§5),
                 bukan hanya saat sesi baru
                     │
                 agent
```

---

## 8. Hal yang perlu diputuskan saat review

1. **§5**: apakah `fresh` harus berarti "sesi baru", bukan "sesi tidak
   di-resume"? Kalau iya, handoff hanya dikirim sekali per sesi.
2. **§2**: `set_acp(id, slug, NULL)` menghapus `acp_session_id`. Apakah sesi lama
   sebaiknya disimpan agar kembali ke agent lama bisa melanjutkan?
3. **§2.1**: handoff dibangun **sebelum** `ensure_session` tahu apakah sesinya
   baru. Kalau ternyata sesi di-resume, pekerjaan itu sia-sia — dan tetap
   tertulis di log sebagai "handoff built".
4. **§3**: `list_agent_sessions` memakai `cwd = HOME` untuk prosesnya, bukan
   workspace chat. Apakah itu yang diinginkan untuk agent yang cakupannya
   per-direktori?
