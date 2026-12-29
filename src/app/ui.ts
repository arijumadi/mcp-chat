import { create } from "zustand";

/** Which page of the command palette is showing. */
export type PalettePage = "root" | "models" | "workspaces";

interface UiState {
  /** The conversation search (Ctrl+K). */
  quickOpen: boolean;
  /** The command palette; null when closed. */
  palette: { page: PalettePage; query: string } | null;
  /** Read-only preview modal for a clicked `file://` link; null when closed. */
  filePreview: { url: string } | null;
  openQuick: () => void;
  closeQuick: () => void;
  openPalette: (page?: PalettePage, query?: string) => void;
  closePalette: () => void;
  openFilePreview: (url: string) => void;
  closeFilePreview: () => void;
}

/**
 * Transient overlays. They live apart from the main store because several
 * unrelated places (shortcuts, the sidebar, the palette itself) open them.
 */
export const useUi = create<UiState>((set) => ({
  quickOpen: false,
  palette: null,
  filePreview: null,
  // Only one overlay at a time.
  openQuick: () => set({ quickOpen: true, palette: null, filePreview: null }),
  closeQuick: () => set({ quickOpen: false }),
  openPalette: (page = "root", query = "") =>
    set({ palette: { page, query }, quickOpen: false, filePreview: null }),
  closePalette: () => set({ palette: null }),
  openFilePreview: (url) =>
    set({ filePreview: { url }, quickOpen: false, palette: null }),
  closeFilePreview: () => set({ filePreview: null }),
}));
