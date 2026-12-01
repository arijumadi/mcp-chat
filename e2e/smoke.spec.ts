import { expect, test } from "@playwright/test";

test("boots, sends a scripted message and renders a tool card", async ({ page }) => {
  await page.goto("/?mock=1");
  await expect(page.getByText("Jarvis").first()).toBeVisible();
  await expect(page.getByText("Welcome to Jarvis").first()).toBeVisible();

  await page.getByRole("button", { name: "New chat" }).first().click();
  const composer = page.getByRole("textbox", { name: "Message" });
  await expect(composer).toBeVisible();
  await composer.fill("Hello from Playwright");
  await composer.press("Enter");

  await expect(page.getByText(/I received/)).toBeVisible({ timeout: 15_000 });
  const summary = page.getByRole("button", { name: /Used 1 tool/ });
  await expect(summary).toBeVisible();
  // Completed turns auto-collapse to one summary row. Opening it reveals the compact tool rows.
  await expect(summary).toHaveAttribute("aria-expanded", "false");
  await summary.click();
  await expect(summary).toHaveAttribute("aria-expanded", "true");
  const row = page.getByRole("button", { name: /Mock MCP\/echo/ });
  await expect(row).toBeVisible();
  await expect(row).toHaveAttribute("aria-expanded", "false");
  await expect(row.getByRole("img", { name: "completed" })).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Arguments", { exact: true })).toHaveCount(0);
  await row.click();
  await expect(row).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByText("Arguments", { exact: true })).toBeVisible();
  await expect(page.getByText("Result", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Send message" })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByText(/I received/)).toBeVisible();
});

test("sends directly from the empty chat screen without clicking New chat", async ({ page }) => {
  await page.goto("/?mock=1");
  await expect(page.getByText("A quiet place to talk to your tools.")).toBeVisible();
  const composer = page.getByRole("textbox", { name: "Message" });
  await expect(composer).toBeVisible();
  await composer.fill("Hello directly from home");
  await composer.press("Enter");
  await expect(page.getByText(/I received/)).toBeVisible({ timeout: 15_000 });
});

test("quick switcher finds the demo conversation", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.keyboard.press("Control+k");
  const input = page.getByPlaceholder("Search conversations…");
  await expect(input).toBeVisible();
  await input.fill("Welcome");
  await expect(page.getByRole("dialog").getByText("Welcome to Jarvis")).toBeVisible();
  await page.keyboard.press("Enter");
  await expect(page.getByText("What can you do with MCP tools?")).toBeVisible();
});

test("changes the reasoning effort for a chat", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByRole("button", { name: "New chat" }).first().click();
  const trigger = page.getByRole("button", { name: "Reasoning effort: Default" });
  await expect(trigger).toBeVisible();
  await trigger.click();
  await page.getByRole("option", { name: /Max/ }).click();
  await expect(
    page.getByRole("button", { name: "Reasoning effort: Max" }),
  ).toBeVisible();
});

test("settings, MCP, and skills screens render", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByRole("complementary").getByRole("button", { name: "Settings" }).click();
  // Opening Settings closes the sidebar on desktop for a clean full-width layout.
  await expect(page.getByRole("complementary")).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Providers" })).toBeVisible();
  await expect(page.getByText("Mock provider")).toBeVisible();
  await page.getByRole("tab", { name: "Data & About" }).click();
  await page.getByRole("button", { name: "Check for updates" }).click();
  await expect(page.getByText("You're up to date.")).toBeVisible();

  // Returning to chat restores the sidebar on desktop.
  await page.getByRole("button", { name: "Back to chat" }).click();
  await expect(page.getByRole("complementary")).toBeVisible();

  await page.getByRole("complementary").getByRole("button", { name: "MCP servers" }).click();
  await expect(page.getByText("Mock MCP").first()).toBeVisible();
  await page.getByRole("button", { name: "Show tools" }).click();
  await expect(page.getByText("Echo text back")).toBeVisible();

  await page.getByRole("complementary").getByRole("button", { name: "Skills" }).click();
  await expect(page.getByText("Global skill settings")).toBeVisible();
  await expect(page.getByText("excalidraw").first()).toBeVisible();
  const skillToggle = page.getByRole("switch", { name: "Enable excalidraw" });
  await expect(skillToggle).toHaveAttribute("aria-checked", "true");
  await skillToggle.click();
  await expect(skillToggle).toHaveAttribute("aria-checked", "false");
  await expect(page.getByText(/disabled for all chats/)).toBeVisible();
});


test("revert moves a user message back into the composer", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByRole("button", { name: "New chat" }).first().click();
  const composer = page.getByRole("textbox", { name: "Message" });
  await composer.fill("Edit this message");
  await composer.press("Enter");
  await expect(page.getByRole("button", { name: "Send message" })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.getByText(/I received/)).toBeVisible();

  await page.getByTestId("user-message").last().hover();
  await page.getByRole("button", { name: "Revert message" }).click();
  await page.getByRole("button", { name: "Revert", exact: true }).click();

  await expect(composer).toHaveValue("Edit this message");
  await expect(page.getByText(/I received/)).toHaveCount(0);
  await expect(page.getByTestId("user-message")).toHaveCount(0);
});

test("adds a local npx MCP server over stdio", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByRole("complementary").getByRole("button", { name: "MCP servers" }).click();
  await page.getByRole("button", { name: "Add server" }).click();
  const dialog = page.getByRole("dialog");

  await dialog.getByRole("textbox", { name: "Name" }).fill("Local files");
  await dialog.getByRole("combobox", { name: "Transport" }).selectOption("stdio");
  await expect(dialog.getByRole("textbox", { name: "Command" })).toHaveValue("npx");
  await dialog
    .getByRole("textbox", { name: "Arguments (one per line)" })
    .fill("-y\n@modelcontextprotocol/server-filesystem\n/tmp");
  await dialog.getByRole("button", { name: "Test connection" }).click();
  await expect(dialog.getByText(/mock-stdio/)).toBeVisible();
  await expect(dialog.getByText(/stdio · 1 tools/)).toBeVisible();

  await dialog.getByRole("button", { name: "Add server" }).click();
  await expect(page.getByText("Local files").first()).toBeVisible();
  await expect(
    page.getByText("npx -y @modelcontextprotocol/server-filesystem /tmp").first(),
  ).toBeVisible();
});

test("connects a remote MCP server with OAuth", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByRole("complementary").getByRole("button", { name: "MCP servers" }).click();
  await page.getByRole("button", { name: "Add server" }).click();
  const dialog = page.getByRole("dialog");

  await dialog.getByRole("textbox", { name: "Name" }).fill("T3 Code");
  await dialog
    .getByRole("textbox", { name: "Server URL" })
    .fill("https://t3.example.test/mcp");
  await dialog.getByRole("combobox", { name: "Auth" }).selectOption("oauth");
  await dialog.getByRole("button", { name: "Save and connect" }).click();

  await expect(dialog.getByText("OAuth connected")).toBeVisible({ timeout: 10_000 });
  await expect(dialog.getByRole("button", { name: "Reconnect" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByText("T3 Code").first()).toBeVisible();
});

test("opens the workspace tree and adds a line comment to the composer", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByText("Welcome to Jarvis").first().click();
  await page.getByRole("button", { name: "Open workspace files" }).click();
  await page.getByRole("button", { name: "src", exact: true }).click();
  await page.getByRole("button", { name: "main.ts", exact: true }).click();
  await expect(page.getByText('return "hi";')).toBeVisible();
  await expect(page.locator(".workspace-panel .hljs-keyword").first()).toBeVisible();

  await page.getByText('return "hi";').click();
  await page.getByRole("textbox", { name: "File context comment" }).fill("handle the empty case");
  await page.getByRole("button", { name: "Comment", exact: true }).click();

  await expect(page.getByText("src/main.ts:2")).toBeVisible();
  await expect(page.getByText("handle the empty case").first()).toBeVisible();

  await page.getByRole("button", { name: "Edit context from src/main.ts" }).click();
  await page
    .getByRole("textbox", { name: "Edit file context comment" })
    .fill("check the fallback path too");
  await page.getByRole("button", { name: "Save comment" }).click();
  await expect(page.getByText("check the fallback path too")).toBeVisible();

  await page.getByRole("button", { name: "Send message" }).click();
  const userMessage = page.getByTestId("user-message").last();
  await expect(userMessage.getByText("src/main.ts:2")).toBeVisible();
  await expect(userMessage.getByText("check the fallback path too")).toBeVisible();

  await expect(page.getByRole("button", { name: "Send message" })).toBeVisible({
    timeout: 15_000,
  });
  await userMessage.hover();
  await userMessage.getByRole("button", { name: "Revert message" }).click();
  await page.getByRole("button", { name: "Revert", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Remove context from src/main.ts" }),
  ).toBeVisible();
  await expect(page.getByText("check the fallback path too")).toBeVisible();
});

test("previews images and toggles rendered markdown in the workspace", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByText("Welcome to Jarvis").first().click();
  await page.getByRole("button", { name: "Open workspace files" }).click();

  await page.getByRole("button", { name: "preview.png", exact: true }).click();
  await expect(page.getByAltText("preview.png")).toBeVisible();

  await page.getByRole("button", { name: "README.md", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Demo workspace" })).toBeVisible();

  await page.getByRole("button", { name: "Source", exact: true }).click();
  await expect(page.getByText("# Demo workspace")).toBeVisible();

  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Demo workspace" })).toBeVisible();
});

test("resizes the workspace panel and file tree", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByText("Welcome to Jarvis").first().click();
  await page.getByRole("button", { name: "Open workspace files" }).click();

  const panel = page.locator(".workspace-panel");
  const tree = page.locator(".workspace-tree");
  const panelWidth = (await panel.boundingBox())?.width ?? 0;
  const treeWidth = (await tree.boundingBox())?.width ?? 0;

  await page.getByRole("separator", { name: "Resize workspace panel" }).press("ArrowLeft");
  await expect
    .poll(async () => (await panel.boundingBox())?.width ?? 0)
    .toBeGreaterThan(panelWidth);

  await page.getByRole("separator", { name: "Resize file tree" }).press("ArrowRight");
  await expect
    .poll(async () => (await tree.boundingBox())?.width ?? 0)
    .toBeGreaterThan(treeWidth);
});

test("a long path without spaces wraps inside the user bubble", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByRole("button", { name: "New chat" }).first().click();
  const composer = page.getByRole("textbox", { name: "Message" });
  const longPath = `C:\\Users\\ari\\${"a".repeat(240)}.png`;
  await composer.fill(longPath);
  await composer.press("Enter");

  const bubble = page.getByTestId("user-text").last();
  await expect(bubble).toBeVisible();
  await expect(bubble).toHaveText(longPath);
  const overflow = await bubble.evaluate((element) => element.scrollWidth - element.clientWidth);
  expect(overflow).toBeLessThanOrEqual(1);
});

test("captures README screenshots", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByText("Welcome to Jarvis").first().click();
  await expect(page.getByText("What can you do with MCP tools?")).toBeVisible();
  await page.locator("header").getByRole("button", { name: /MCP/ }).click();
  await expect(page.getByText("MCP servers for this chat")).toBeVisible();
  await expect(page.getByText("Tool delivery")).toHaveCount(0);
  await expect(page.getByText("Context estimate")).toHaveCount(0);
  await expect(page.getByText("Compact now")).toHaveCount(0);
  await page.locator("header").getByRole("button", { name: /MCP/ }).click();
  await page.getByText("What can you do with MCP tools?").click();
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.mouse.move(10, 10);
  await page.screenshot({ path: "docs/screenshots/chat.png", fullPage: false });

  await page.getByRole("complementary").getByRole("button", { name: "Settings" }).click();
  await expect(page.getByRole("heading", { name: "Providers" })).toBeVisible();
  await expect(page.getByRole("complementary")).toHaveCount(0);
  await page.screenshot({ path: "docs/screenshots/settings.png", fullPage: false });

  await page.getByRole("button", { name: "Back to chat" }).click();
  await page.getByRole("complementary").getByRole("button", { name: "MCP servers" }).click();
  await page.getByRole("button", { name: "Show tools" }).click();
  await expect(page.getByText("Echo text back")).toBeVisible();
  await page.screenshot({ path: "docs/screenshots/servers.png", fullPage: false });
});

test("export picker filters and selects a conversation", async ({ page }) => {
  await page.goto("/?mock=1");
  await page.getByRole("complementary").getByRole("button", { name: "Settings" }).click();
  await page.getByRole("tab", { name: "Data & About" }).click();

  const picker = page.getByRole("button", { name: "Export conversation" });
  await expect(picker).toBeVisible();
  await expect(picker).toContainText("Welcome to Jarvis");

  await picker.click();
  await expect(page.getByRole("listbox", { name: "Conversations" })).toBeVisible();
  const search = page.getByRole("textbox", { name: "Search export conversations" });
  await search.fill("Welcome");
  await expect(page.getByRole("option", { name: "Welcome to Jarvis" })).toBeVisible();
  await page.getByRole("option", { name: "Welcome to Jarvis" }).click();

  await expect(page.getByRole("listbox", { name: "Conversations" })).toHaveCount(0);
  await expect(picker).toContainText("Welcome to Jarvis");
});

test.describe("mobile sidebar drawer", () => {
  test.use({ viewport: { width: 393, height: 852 } });

  test("starts closed on phones, opens smoothly, and closes when picking a thread", async ({
    page,
  }) => {
    await page.goto("/?mock=1");
    await expect(page.getByRole("complementary")).toHaveCount(0);
    await page.getByRole("button", { name: "Open sidebar" }).click();
    await expect(page.getByRole("complementary")).toBeVisible();
    await page.getByRole("complementary").getByText("Welcome to Jarvis").click();
    await expect(page.getByText("What can you do with MCP tools?")).toBeVisible();
    await expect(page.getByRole("complementary")).toHaveCount(0);
  });
});
