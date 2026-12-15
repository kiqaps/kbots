import fs from "node:fs";
import type { Page } from "@playwright/test";
import {
  assertNoHorizontalOverflow,
  captureVerificationScreenshot,
  expect,
  test,
} from "./fixtures";

async function createBotViaUi(page: Page, isMobile: boolean, name: string) {
  const emptyBtn = page.getByTestId("empty-create-bot-btn");
  if (await emptyBtn.isVisible().catch(() => false)) {
    await emptyBtn.click();
  } else if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await page.getByTestId("drawer-new-bot-btn").click();
  } else {
    await page.getByTestId("new-bot-btn").click();
  }

  await expect(page.getByTestId("bot-form")).toBeVisible();
  await expect(page.locator("#bot-harness")).toHaveCount(0);
  await page.fill("#bot-name", name);
  await page.fill("#bot-desc", "Automated E2E verification bot");
  await page.fill("#bot-model", "gpt-4o-mini");
  await page.selectOption("#bot-sandbox", "emulator_cua");
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();

  await expect(page.getByTestId("active-bot-name")).toHaveText(name);
}

test("chat: streaming markdown, MCP tool calls, cancel turn, memory & notifications", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `ChatBot ${tag}`;

  await page.goto("/");
  await createBotViaUi(page, isMobile, botName);

  // Send prompt that invokes internal MCP tools (memory_note + notify_user)
  const alertTitle = `Deploy Alert ${tag}`;
  const prompt = `Save memory [call:kbots.memory_note text="release_tag: kbots-v1-ready"] and notify [call:kbots.notify_user title="${alertTitle}" body="All systems nominal"]`;
  await page.getByTestId("chat-input").fill(prompt);
  await page.getByTestId("chat-send-btn").click();

  // Wait for tool-call cards & assistant reply
  await expect(page.getByTestId("tool-call-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-msg-assistant").first()).toBeVisible({ timeout: 20_000 });
  // Expand the first tool call card to verify inspector
  await page.getByTestId("tool-call-card").first().locator("button").first().click();

  await assertNoHorizontalOverflow(page);
  const chatShot = await captureVerificationScreenshot(page, testInfo, "chat-streaming");
  expect(fs.statSync(chatShot).size).toBeGreaterThan(1000);

  // Test incremental token streaming (no static "Streaming..." placeholder) & Stop / Cancel on slow turn
  await page.getByTestId("chat-input").fill("Run slow task [simulate:slow ms=10000]");
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("chat-stop-btn")).toBeVisible({ timeout: 10_000 });
  const streamingMsg = page.getByTestId("chat-msg-assistant").last();
  await expect(page.getByText("Streaming...")).toHaveCount(0);
  // First token arrives live while the turn is still streaming
  await expect(streamingMsg).toContainText("tick-0", { timeout: 10_000 });
  await expect(page.getByTestId("chat-stop-btn")).toBeVisible();
  await expect(streamingMsg.locator('[data-streaming="true"]')).toBeVisible();
  await expect(page.getByText("Streaming...")).toHaveCount(0);
  // Subsequent tokens appear progressively before turn completion/cancel
  await expect(streamingMsg).toContainText("tick-2", { timeout: 10_000 });
  await expect(page.getByTestId("chat-stop-btn")).toBeVisible();
  await page.getByTestId("chat-stop-btn").click();
  await expect(page.getByTestId("msg-cancelled-badge")).toBeVisible({ timeout: 15_000 });

  // Verify OptMem Memory panel: wake view, add note with byte counter, nap/zoom/forget, config & regex recall
  if (isMobile) {
    await page.getByTestId("mobile-tab-routines").click();
    await page.getByTestId("mobile-subtab-memory").click();
  } else {
    await page.getByTestId("right-tab-memory").click();
  }
  await expect(page.getByTestId("memory-total-count")).toContainText("1 memory", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("memory-list")).toContainText("release_tag: kbots-v1-ready");

  // Append a second memory via UI form and check live UTF-8 byte counter + pending compression count
  await page.getByTestId("memory-note-input").fill("deploy_env: staging verified");
  await expect(page.getByTestId("memory-byte-counter")).toContainText("28 / 280 B");
  await page.getByTestId("memory-note-submit").click();
  await expect(page.getByTestId("memory-total-count")).toContainText("2 memories", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("memory-pending-count")).toContainText("1 pending");
  await expect(page.getByTestId("memory-list")).toContainText("deploy_env: staging verified");

  // Compress block 0-1 via inline memory_nap from chat, then inspect summary zoom & forget in UI
  if (isMobile) {
    await page.getByTestId("mobile-tab-chat").click();
  }
  await page
    .getByTestId("chat-input")
    .fill(
      'Compress [call:kbots.memory_nap block_id="0-1" summary="Release v1 ready and staging verified"]',
    );
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("chat-msg-assistant").last()).toContainText("0-1 saved.", {
    timeout: 20_000,
  });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  if (isMobile) {
    await page.getByTestId("mobile-tab-routines").click();
    await page.getByTestId("mobile-subtab-memory").click();
  }
  await expect(page.getByTestId("memory-pending-count")).toContainText("0 pending", {
    timeout: 10_000,
  });

  // Lower WAKE_LINES=1 in Config so #0-1 renders as a collapsible summary node
  await page.getByTestId("memory-config-toggle").click();
  await expect(page.getByTestId("memory-config-panel")).toBeVisible();
  await page.getByTestId("memory-config-wake-lines").fill("1");
  await page.getByTestId("memory-config-save-btn").click();

  await expect(page.getByTestId("memory-summary-0-1")).toContainText(
    "Release v1 ready and staging verified",
    { timeout: 10_000 },
  );

  // Zoom into #0-1 to see both raw memories
  await page.getByTestId("memory-zoom-0-1").click();
  await expect(page.getByTestId("memory-zoom-children-0-1")).toContainText(
    "release_tag: kbots-v1-ready",
    { timeout: 10_000 },
  );
  await expect(page.getByTestId("memory-zoom-children-0-1")).toContainText(
    "deploy_env: staging verified",
  );

  // Forget summary #0-1 -> pending compression returns while raw memories remain searchable
  await page.getByTestId("memory-forget-0-1").click();
  await expect(page.getByTestId("memory-pending-count")).toContainText("1 pending", {
    timeout: 10_000,
  });

  // Reset config back to defaults
  await page.getByTestId("memory-config-reset-btn").click();
  await expect(page.getByTestId("memory-config-wake-lines")).toHaveValue("96", {
    timeout: 10_000,
  });

  // Regex recall search (case-insensitive)
  await page.getByTestId("memory-search-input").fill("KBOTS-V1");
  await expect(page.getByTestId("memory-recall-meta")).toContainText("1 match", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("memory-list")).toContainText("release_tag: kbots-v1-ready");
  await page.getByTestId("memory-search-input").fill("");

  // Verify Notifications popover received notify_user
  await page.getByTestId("notifications-trigger").click();
  await expect(page.getByText(alertTitle, { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await assertNoHorizontalOverflow(page);
});

test("computer: live screen update via agent tool, PTY terminal & file explorer CRUD", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `ComputerBot ${tag}`;

  await page.goto("/");
  await createBotViaUi(page, isMobile, botName);

  // Navigate agent browser via chat so sandbox auto-starts and renders https://kbots.dev
  await page
    .getByTestId("chat-input")
    .fill('Open site [call:cua.browser_navigate url="https://kbots.dev"]');
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("tool-call-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  // Open Computer panel -> Screen tab
  if (isMobile) {
    await page.getByTestId("mobile-tab-computer").click();
  } else {
    await page.getByTestId("right-tab-computer").click();
  }
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("running", {
    timeout: 15_000,
  });
  await expect(page.getByTestId("computer-screen-img")).toBeVisible({ timeout: 15_000 });
  const initialSrc = await page.getByTestId("computer-screen-img").getAttribute("src");
  expect(initialSrc?.startsWith("blob:")).toBe(true);

  await assertNoHorizontalOverflow(page);
  const screenShot = await captureVerificationScreenshot(page, testInfo, "computer-screen");
  expect(fs.statSync(screenShot).size).toBeGreaterThan(1000);

  // Switch to Terminal tab (xterm.js PTY)
  await page.getByTestId("computer-tab-terminal").click();
  await expect(page.getByTestId("computer-terminal")).toBeVisible({ timeout: 10_000 });
  await expect(page.getByTestId("computer-terminal")).toContainText("kbots-sandbox", {
    timeout: 10_000,
  });
  await page.getByTestId("computer-terminal").click();
  await page.keyboard.type("echo pty_ok", { delay: 15 });
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("computer-terminal")).toContainText("pty_ok", {
    timeout: 10_000,
  });

  await assertNoHorizontalOverflow(page);
  const termShot = await captureVerificationScreenshot(page, testInfo, "computer-terminal");
  expect(fs.statSync(termShot).size).toBeGreaterThan(1000);

  // Switch to Files tab -> Create, Edit, Save, Delete
  await page.getByTestId("computer-tab-files").click();
  await expect(page.getByTestId("computer-files")).toBeVisible();
  await page.getByTestId("new-file-input").fill("notes.txt");
  await page.getByTestId("computer-files").locator('button[type="submit"]').click();
  await expect(page.getByRole("button", { name: /notes\.txt/ }).first()).toBeVisible({
    timeout: 10_000,
  });

  await page.getByRole("button", { name: /notes\.txt/ }).first().click();
  await expect(page.getByTestId("file-editor-textarea")).toBeVisible({ timeout: 10_000 });
  await page.getByTestId("file-editor-textarea").fill("Hello from kbots Computer!");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("button", { name: "Save" })).toBeEnabled({ timeout: 10_000 });

  await assertNoHorizontalOverflow(page);
  const filesShot = await captureVerificationScreenshot(page, testInfo, "computer-files");
  expect(fs.statSync(filesShot).size).toBeGreaterThan(1000);

  // Delete file
  await page.getByRole("button", { name: "Delete notes.txt" }).click();
  await expect(page.getByRole("button", { name: /notes\.txt/ })).toHaveCount(0, {
    timeout: 10_000,
  });
});

test("routines & integrations: bot creates routine, run now, local emulator slack & subscriptions", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `OpsBot ${tag}`;
  const routineName = `Checkin ${tag}`;

  await page.goto("/");
  await createBotViaUi(page, isMobile, botName);

  // Bot creates a routine via internal MCP during chat
  await page
    .getByTestId("chat-input")
    .fill(
      `Schedule routine [call:kbots.routines_create name="${routineName}" trigger_type="cron" cron_expr="0 9 * * *" prompt="Daily check ok"]`,
    );
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("tool-call-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  // Switch to Routines panel and verify bot-created routine badge
  if (isMobile) {
    await page.getByTestId("mobile-tab-routines").click();
    await page.getByTestId("mobile-subtab-routines").click();
  } else {
    await page.getByTestId("right-tab-routines").click();
  }
  await expect(page.getByTestId("routines-panel")).toContainText(routineName, {
    timeout: 15_000,
  });
  await expect(page.getByTestId("routine-created-by-bot").first()).toBeVisible();

  // Trigger Run Now and verify run succeeds
  await page.getByTestId("run-routine-now-btn").first().click();
  await expect(page.getByTestId("routine-run-item").first()).toContainText("succeeded", {
    timeout: 20_000,
  });

  await assertNoHorizontalOverflow(page);
  const routinesShot = await captureVerificationScreenshot(page, testInfo, "routines");
  expect(fs.statSync(routinesShot).size).toBeGreaterThan(1000);

  // Navigate to Integrations -> Create Local Slack Emulator integration -> Test Connection -> Add Subscription
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
    await page.getByTestId("mobile-settings-integrations").click();
  } else {
    await page.getByTestId("nav-integrations").click();
  }
  await expect(page.getByTestId("integrations-page")).toBeVisible();

  await page.getByTestId("add-integration-btn").click();
  await page.getByTestId("integration-kind-select").selectOption("slack");
  await page.getByTestId("use-local-emulator-btn").click();
  await page.getByTestId("integration-name-input").fill(`Slack Emu ${tag}`);
  await page.getByTestId("save-integration-btn").click();

  const slackCard = page
    .getByTestId("integration-card")
    .filter({ hasText: `Slack Emu ${tag}` })
    .first();
  await expect(slackCard).toBeVisible({ timeout: 10_000 });

  // Test Connection
  await slackCard.getByRole("button", { name: "Test Connection" }).click();
  await expect(slackCard.getByTestId("integration-test-result")).toContainText("slack_post_message", {
    timeout: 10_000,
  });

  // Add Event-to-Routine Subscription
  await slackCard.getByRole("button", { name: "Subscribe" }).click();
  await expect(slackCard.getByTestId("subscription-item").first()).toContainText("app_mention", {
    timeout: 10_000,
  });

  await assertNoHorizontalOverflow(page);
  const intShot = await captureVerificationScreenshot(page, testInfo, "integrations");
  expect(fs.statSync(intShot).size).toBeGreaterThan(1000);

  // Navigate to System Settings -> Verify probes & capture screenshot
  if (isMobile) {
    await page.getByTestId("mobile-settings-system").click();
  } else {
    await page.getByTestId("nav-system").click();
  }
  await expect(page.getByRole("banner").getByText("System Settings")).toBeVisible();
  await assertNoHorizontalOverflow(page);
  const sysShot = await captureVerificationScreenshot(page, testInfo, "system-settings");
  expect(fs.statSync(sysShot).size).toBeGreaterThan(1000);
});

async function openNewBotDialog(page: Page, isMobile: boolean) {
  const emptyBtn = page.getByTestId("empty-create-bot-btn");
  if (await emptyBtn.isVisible().catch(() => false)) {
    await emptyBtn.click();
  } else if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await page.getByTestId("drawer-new-bot-btn").click();
  } else {
    await page.getByTestId("new-bot-btn").click();
  }
  await expect(page.getByTestId("bot-form")).toBeVisible();
}

test("bot form dialog: displays Docker & Cua image readiness warnings and quick actions", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");

  let probePayload = {
    docker_available: false,
    docker_version: null as string | null,
    docker_endpoint: "unix:///var/run/docker.sock",
    cua_image_present: false,
    default_image: "ghcr.io/trycua/linux:24.04",
    emulator_available: true,
    message:
      "Cannot connect to Docker daemon at unix:///var/run/docker.sock (default Docker socket): Permission denied (os error 13). Check socket permissions or switch to 'emulator_cua'.",
    pull_in_progress: false,
    pull_status: null as string | null,
    pull_progress_pct: null as number | null,
    pull_error: null as string | null,
  };

  await page.route("**/api/system/sandboxes", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(probePayload),
    });
  });

  await page.route("**/api/system/sandboxes/pull", async (route) => {
    probePayload = {
      ...probePayload,
      pull_in_progress: true,
      pull_status: "Downloading layer-1 (42%)",
      pull_progress_pct: 42,
      pull_error: null,
      message: "Pulling Cua image (ghcr.io/trycua/linux:24.04): Downloading layer-1 (42%)",
    };
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(probePayload),
    });
  });

  // 1. Docker unreachable -> warning shown, Docker option renamed from "Docker Cua" to "Docker",
  //    and quick switch to Emulator Cua works in --emulator-mode
  await page.goto("/");
  await openNewBotDialog(page, isMobile);
  await expect(page.locator("#bot-harness")).toHaveCount(0);
  await expect(page.locator('#bot-sandbox option[value="docker_cua"]')).toHaveText(
    "Docker (unavailable)",
  );
  await expect(page.locator('#bot-sandbox option[value="emulator_cua"]')).toHaveCount(1);
  await page.selectOption("#bot-sandbox", "docker_cua");

  const warning = page.getByTestId("sandbox-readiness-warning");
  await expect(warning).toBeVisible();
  await expect(warning).toContainText("Docker daemon is not reachable");
  await expect(warning).toContainText("Permission denied");
  await assertNoHorizontalOverflow(page);

  await page.getByTestId("disable-computer-sandbox-btn").click();
  await expect(page.locator("#bot-sandbox")).toHaveValue("none");
  await expect(page.getByTestId("sandbox-disabled-info")).toBeVisible();
  await expect(warning).toHaveCount(0);

  await page.selectOption("#bot-sandbox", "docker_cua");
  await expect(warning).toBeVisible();

  await page.getByTestId("switch-emulator-sandbox-btn").click();
  await expect(page.locator("#bot-sandbox")).toHaveValue("emulator_cua");
  await expect(warning).toHaveCount(0);

  // Close dialog
  await page.getByTestId("bot-form").getByRole("button", { name: "Cancel" }).click();

  // 2. Docker ready, Cua image not pulled -> auto-pull notice + Pull Image Now action + System Settings link
  probePayload = {
    docker_available: true,
    docker_version: "27.4.0",
    docker_endpoint: "unix:///var/run/docker.sock",
    cua_image_present: false,
    default_image: "ghcr.io/trycua/linux:24.04",
    emulator_available: true,
    message:
      "Docker daemon ready (unix:///var/run/docker.sock); ghcr.io/trycua/linux:24.04 will be pulled automatically on first sandbox start",
    pull_in_progress: false,
    pull_status: null,
    pull_progress_pct: null,
    pull_error: null,
  };

  await page.reload();
  await openNewBotDialog(page, isMobile);
  await page.selectOption("#bot-sandbox", "docker_cua");

  await expect(warning).toBeVisible();
  await expect(warning).toContainText("Cua sandbox image will be pulled automatically");
  await expect(warning).toContainText("ghcr.io/trycua/linux:24.04");
  await assertNoHorizontalOverflow(page);

  // Trigger optional Pull Image Now action -> shows live pulling progress
  await page.getByTestId("pull-cua-image-btn").click();
  await expect(warning).toContainText("Pulling Cua sandbox image...");
  await expect(warning).toContainText("42% complete");

  await page.getByTestId("sandbox-warning-system-settings-btn").click();
  await expect(page.getByRole("banner").getByText("System Settings")).toBeVisible();

  // 3. Docker ready and Cua image present -> ready indicator shown
  probePayload = {
    docker_available: true,
    docker_version: "27.4.0",
    docker_endpoint: "unix:///var/run/docker.sock",
    cua_image_present: true,
    default_image: "ghcr.io/trycua/linux:24.04",
    emulator_available: true,
    message: "Docker daemon (unix:///var/run/docker.sock) and Cua image ready",
    pull_in_progress: false,
    pull_status: null,
    pull_progress_pct: null,
    pull_error: null,
  };

  await page.goto("/");
  await openNewBotDialog(page, isMobile);
  await page.selectOption("#bot-sandbox", "docker_cua");

  await expect(page.getByTestId("sandbox-readiness-warning")).toHaveCount(0);
  await expect(page.getByTestId("sandbox-readiness-ready")).toBeVisible();
  await expect(page.getByTestId("sandbox-readiness-ready")).toContainText(
    "Docker v27.4.0 and Cua image ready",
  );
  await expect(page.locator('#bot-sandbox option[value="docker_cua"]')).toContainText("Docker (");
  await expect(page.locator('#bot-sandbox option[value="docker_cua"]')).not.toContainText(
    "Docker Cua",
  );
  await assertNoHorizontalOverflow(page);
  await page.getByTestId("bot-form").getByRole("button", { name: "Cancel" }).click();

  // 4. Non-emulator mode -> Emulator Cua computer provider is hidden from bot setup
  await page.route("**/api/health", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        status: "ok",
        version: "1.3.1",
        emulator_mode: false,
        dev_no_auth: true,
        mcp_protocol_version: "2025-06-18",
      }),
    });
  });
  probePayload = {
    docker_available: false,
    docker_version: null,
    docker_endpoint: "unix:///var/run/docker.sock",
    cua_image_present: false,
    default_image: "ghcr.io/trycua/linux:24.04",
    emulator_available: false,
    message: "Docker daemon is not reachable.",
    pull_in_progress: false,
    pull_status: null,
    pull_progress_pct: null,
    pull_error: null,
  };

  await page.goto("/");
  await openNewBotDialog(page, isMobile);
  await expect(page.locator("#bot-harness")).toHaveCount(0);
  await expect(page.locator('#bot-sandbox option[value="emulator_cua"]')).toHaveCount(0);
  await expect(page.locator('#bot-sandbox option[value="docker_cua"]')).toHaveText(
    "Docker (unavailable)",
  );
  await page.selectOption("#bot-sandbox", "docker_cua");
  await expect(page.getByTestId("sandbox-readiness-warning")).toBeVisible();
  await expect(page.getByTestId("switch-emulator-sandbox-btn")).toHaveCount(0);
  await assertNoHorizontalOverflow(page);
});

const MOCK_HARNESS_PROBES = [
  {
    kind: "emulator",
    name: "kbots-emulator",
    display_name: "In-Process Emulator",
    available: true,
    version: "1.2.2",
    provider_count: 0,
    configured_providers: [],
    message: "Deterministic in-process agent emulator",
  },
  {
    kind: "rig",
    name: "rig",
    display_name: "Embedded Rig Runtime",
    available: true,
    version: "0.47.2",
    provider_count: 2,
    configured_providers: ["OpenAI Gateway", "ChatGPT Plus"],
    message: "Ready (2 enabled providers configured in workspace)",
  },
];

const MOCK_PROVIDERS = [
  {
    id: "prov_compat_1",
    workspace_id: "ws_e2e",
    kind: "openai_compatible",
    name: "OpenAI Gateway",
    is_default: true,
    enabled: true,
    base_url: "https://api.openai.com/v1",
    api_mode: "chat",
    default_model: "gpt-4o-mini",
    has_api_key: true,
    has_custom_headers: true,
    custom_header_keys: ["X-Gateway-Key"],
    oauth_connected: false,
    oauth_account_id: null,
    oauth_email: null,
    oauth_plan_type: null,
    oauth_expires_at: null,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  },
  {
    id: "prov_oauth_1",
    workspace_id: "ws_e2e",
    kind: "openai_oauth",
    name: "ChatGPT Plus",
    is_default: false,
    enabled: true,
    base_url: null,
    api_mode: null,
    default_model: "gpt-5.4",
    has_api_key: false,
    has_custom_headers: false,
    custom_header_keys: [],
    oauth_connected: true,
    oauth_account_id: "acct_e2e_1",
    oauth_email: "dev@example.com",
    oauth_plan_type: "plus",
    oauth_expires_at: "2027-01-01T00:00:00Z",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  },
];

async function openEditBotDialog(page: Page, isMobile: boolean, botName: string) {
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
  }
  await page.getByRole("button", { name: `Edit ${botName}` }).first().click();
  await expect(page.getByTestId("bot-form")).toBeVisible();
}

test("bot form dialog & system settings: Rig provider selection, sampling rules, runtime probe & edit hydration", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `RigProviderBot ${tag}`;

  const probePayloads: unknown[] = [];
  const discoverPayloads: Array<{ provider_id?: string; use_default?: boolean }> = [];

  await page.route("**/api/system/harnesses", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(MOCK_HARNESS_PROBES),
    });
  });

  await page.route("**/api/providers", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(MOCK_PROVIDERS),
    });
  });

  await page.route("**/api/providers/discover-models", async (route) => {
    const reqJson = (route.request().postDataJSON() ?? {}) as {
      provider_id?: string;
      use_default?: boolean;
    };
    discoverPayloads.push(reqJson);
    if (reqJson.provider_id === "prov_oauth_1") {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          ok: true,
          models: ["gpt-5.3-codex", "gpt-5.4", "gpt-5.4-mini"],
          message: "Connected to ChatGPT Plus (3 models available)",
        }),
      });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        ok: true,
        models: ["claude-3.5-sonnet", "gpt-4o", "gpt-4o-mini", "o3-mini"],
        message: "Connected to OpenAI Gateway (4 models available)",
      }),
    });
  });

  await page.route("**/api/system/harnesses/probe", async (route) => {
    const reqJson = route.request().postDataJSON();
    probePayloads.push(reqJson);
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        kind: "rig",
        name: "rig",
        display_name: "Embedded Rig Runtime",
        available: true,
        version: "0.47.2",
        provider_count: 1,
        configured_providers: ["OpenAI Gateway"],
        message: "Connected to OpenAI Gateway (o3-mini)",
      }),
    });
  });

  await page.goto("/");
  await openNewBotDialog(page, isMobile);

  await page.fill("#bot-name", botName);
  await expect(page.locator("#bot-harness")).toHaveCount(0);
  await page.selectOption("#bot-sandbox", "emulator_cua");

  await expect(page.getByTestId("rig-config-section")).toBeVisible();
  // Model field is required (not optional) and auto-discovers models for default provider
  await expect(page.locator('label[for="bot-model"]')).toHaveText("Model *");
  const modelInput = page.getByTestId("bot-model-combobox");
  await expect(modelInput).toHaveAttribute("required", "");
  await expect(modelInput).toHaveValue("gpt-4o-mini");
  await expect(page.getByTestId("bot-model-count")).toContainText("4 models");
  expect(discoverPayloads.some((p) => p.provider_id === "prov_compat_1")).toBe(true);

  // Clearing the required model blocks submission
  await page.getByTestId("bot-model-clear-btn").click();
  await expect(modelInput).toHaveValue("");
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("bot-form")).toBeVisible();

  // Filterable combobox shows discovered models and filters as user types
  await page.getByTestId("bot-provider-select").selectOption("prov_compat_1");
  await expect(modelInput).toHaveValue("gpt-4o-mini");
  await page.getByTestId("bot-model-trigger").click();
  await expect(page.getByTestId("bot-model-listbox")).toBeVisible();
  // Opening combobox with pre-selected value still shows all discovered models
  await expect(page.getByTestId("bot-model-option-claude-3.5-sonnet")).toBeVisible();
  await expect(page.getByTestId("bot-model-option-o3-mini")).toBeVisible();

  // Typing filters options live, then selecting picks the filtered model
  await modelInput.fill("o3");
  await expect(page.getByTestId("bot-model-option-o3-mini")).toBeVisible();
  await expect(page.getByTestId("bot-model-option-claude-3.5-sonnet")).toHaveCount(0);
  await page.getByTestId("bot-model-option-o3-mini").click();
  await expect(modelInput).toHaveValue("o3-mini");

  await page.getByTestId("rig-advanced-toggle").click();
  await expect(page.getByTestId("compatible-sampling-fields")).toBeVisible();
  await page.getByTestId("bot-reasoning-effort-select").selectOption("medium");
  await page.fill("#bot-max-turns", "12");
  await page.getByTestId("bot-api-mode-select").selectOption("responses");
  await page.getByTestId("bot-temperature-input").fill("0.3");
  await page.getByTestId("bot-max-tokens-input").fill("2048");

  await page.getByTestId("rig-test-connection-btn").click();
  await expect(page.getByTestId("rig-probe-result")).toContainText("Connected to OpenAI Gateway");
  expect(probePayloads[0]).toEqual({
    provider_id: "prov_compat_1",
    model: "o3-mini",
  });

  await assertNoHorizontalOverflow(page);

  // Save bot
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("active-bot-name")).toHaveText(botName);

  // Re-open Edit dialog and verify saved Rig settings & model hydrate without overwriting
  await openEditBotDialog(page, isMobile, botName);
  await expect(page.getByTestId("bot-provider-select")).toHaveValue("prov_compat_1");
  await expect(modelInput).toHaveValue("o3-mini");
  await expect(page.getByTestId("bot-reasoning-effort-select")).toHaveValue("medium");
  await expect(page.locator("#bot-max-turns")).toHaveValue("12");
  await expect(page.getByTestId("bot-api-mode-select")).toHaveValue("responses");
  await expect(page.getByTestId("bot-temperature-input")).toHaveValue("0.3");
  await expect(page.getByTestId("bot-max-tokens-input")).toHaveValue("2048");

  // Switching to OpenAI OAuth discovers OAuth models, omits sampling controls & api_mode override
  await page.getByTestId("bot-provider-select").selectOption("prov_oauth_1");
  await expect(page.getByTestId("compatible-sampling-fields")).toHaveCount(0);
  await expect(page.getByTestId("oauth-sampling-hidden-note")).toBeVisible();
  await expect(modelInput).toHaveValue("gpt-5.4");
  await expect(page.getByTestId("bot-model-count")).toContainText("3 models");
  expect(discoverPayloads.some((p) => p.provider_id === "prov_oauth_1")).toBe(true);

  // Filter OAuth models via combobox and pick gpt-5.3-codex
  await modelInput.fill("codex");
  await expect(page.getByTestId("bot-model-option-gpt-5.3-codex")).toBeVisible();
  await expect(page.getByTestId("bot-model-option-gpt-5.4")).toHaveCount(0);
  await page.getByTestId("bot-model-option-gpt-5.3-codex").click();
  await expect(modelInput).toHaveValue("gpt-5.3-codex");

  await page.getByTestId("bot-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("bot-form")).toHaveCount(0);

  await openEditBotDialog(page, isMobile, botName);
  await expect(page.getByTestId("bot-provider-select")).toHaveValue("prov_oauth_1");
  await expect(modelInput).toHaveValue("gpt-5.3-codex");
  await expect(page.getByTestId("oauth-sampling-hidden-note")).toBeVisible();
  await page.getByTestId("bot-form").getByRole("button", { name: "Cancel" }).click();

  // Verify System Settings vertical tabs: Runtime & Probes by default, then switch to LLM Providers
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
    await page.getByTestId("mobile-settings-system").click();
  } else {
    await page.getByTestId("nav-system").click();
  }
  await expect(page.getByTestId("system-settings-tablist")).toBeVisible();
  await expect(page.getByTestId("harness-probe-card-rig")).toContainText("Embedded Rig Runtime");
  await expect(page.getByTestId("harness-probe-card-emulator")).toContainText("In-Process Emulator");
  await expect(page.getByTestId("llm-providers-section")).toHaveCount(0);
  await assertNoHorizontalOverflow(page);

  await page.getByTestId("system-settings-tab-providers").click();
  await expect(page).toHaveURL(/\/settings\/system\?tab=providers$/);
  await expect(page.getByTestId("llm-providers-section")).toBeVisible();
  await expect(page.getByTestId("harness-probe-card-rig")).toHaveCount(0);
  await expect(page.getByTestId("provider-card-prov_compat_1")).toContainText("OpenAI Gateway");
  await expect(page.getByTestId("provider-card-prov_oauth_1")).toContainText("ChatGPT Plus");
  await expect(page.getByTestId("provider-card-prov_oauth_1")).toContainText("acct_e2e_1");
  await assertNoHorizontalOverflow(page);
});

test("optional computer: bot with Computer disabled chats, saves memory, and renders disabled Computer panel", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `NoComputerBot ${tag}`;

  await page.goto("/");
  await openNewBotDialog(page, isMobile);
  await page.fill("#bot-name", botName);
  await page.fill("#bot-desc", "Bot without Computer sandbox");
  await page.fill("#bot-model", "gpt-4o-mini");
  await page.selectOption("#bot-sandbox", "none");
  await expect(page.getByTestId("sandbox-disabled-info")).toBeVisible();
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();

  await expect(page.getByTestId("active-bot-name")).toHaveText(botName);

  // Chat turn & memory_note succeed without Computer
  await page
    .getByTestId("chat-input")
    .fill('Save note [call:kbots.memory_note text="no_computer_key: works_without_sandbox"]');
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("tool-call-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });
  await expect(page.getByTestId("msg-failed-banner")).toHaveCount(0);

  // Verify Computer panel shows clean disabled state with Bot Settings CTA
  if (isMobile) {
    await page.getByTestId("mobile-tab-computer").click();
  } else {
    await page.getByTestId("right-tab-computer").click();
  }
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("disabled", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("computer-disabled-state")).toBeVisible();
  await expect(page.getByTestId("computer-enable-bot-settings-btn")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  // Clicking Configure in Bot Settings opens edit dialog hydrated with "none"
  await page.getByTestId("computer-enable-bot-settings-btn").click();
  await expect(page.getByTestId("bot-form")).toBeVisible();
  await expect(page.locator("#bot-sandbox")).toHaveValue("none");
  await page.getByTestId("bot-form").getByRole("button", { name: "Cancel" }).click();
});

test("idle computer lifecycle: starts off, stays off for plain chat, wakes on demand, stops cleanly & persists idle timeout", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `IdleComputerBot ${tag}`;

  await page.goto("/");
  await openNewBotDialog(page, isMobile);
  await page.fill("#bot-name", botName);
  await page.fill("#bot-desc", "Bot with on-demand idle-shutdown Computer");
  await page.fill("#bot-model", "gpt-4o-mini");
  await page.selectOption("#bot-sandbox", "emulator_cua");
  await expect(page.getByTestId("bot-sandbox-idle-timeout")).toBeVisible();
  await page.selectOption("#bot-sandbox-idle-timeout", "300");
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();

  await expect(page.getByTestId("active-bot-name")).toHaveText(botName);

  // 1. Computer starts powered off (sleeping) and does NOT auto-start when viewing Computer panel
  if (isMobile) {
    await page.getByTestId("mobile-tab-computer").click();
  } else {
    await page.getByTestId("right-tab-computer").click();
  }
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("stopped", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("computer-sleeping-state")).toBeVisible();
  await expect(page.getByTestId("computer-idle-policy")).toContainText("5 min");
  await assertNoHorizontalOverflow(page);

  // 2. Plain chat turn (no Computer tools) keeps the Computer powered off
  if (isMobile) {
    await page.getByTestId("mobile-tab-chat").click();
  }
  await page.getByTestId("chat-input").fill("Just a quick question without Computer tools");
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("chat-msg-assistant").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  if (isMobile) {
    await page.getByTestId("mobile-tab-computer").click();
  }
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("stopped");
  await expect(page.getByTestId("computer-sleeping-state")).toBeVisible();

  // 3. Chat turn using a Cua tool wakes the Computer on demand
  if (isMobile) {
    await page.getByTestId("mobile-tab-chat").click();
  }
  await page
    .getByTestId("chat-input")
    .fill('Wake computer [call:cua.browser_navigate url="https://lazy-wake.kbots.dev"]');
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("tool-call-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  if (isMobile) {
    await page.getByTestId("mobile-tab-computer").click();
  }
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("running", {
    timeout: 15_000,
  });
  await expect(page.getByTestId("computer-screen-img")).toBeVisible({ timeout: 15_000 });
  await expect(page.getByTestId("sandbox-idle-indicator")).toBeVisible();

  // 4. Stopping the Computer keeps it powered off (does NOT auto-reconnect and restart!)
  await page.getByRole("button", { name: "Stop" }).click();
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("stopped", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("computer-sleeping-state")).toBeVisible();
  await page.waitForTimeout(2000);
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("stopped");

  // 5. Manual Start Computer button wakes it cleanly, and edit dialog hydrates 5 min idle timeout
  await page.getByTestId("computer-wake-btn").click();
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("running", {
    timeout: 15_000,
  });

  await openEditBotDialog(page, isMobile, botName);
  await expect(page.getByTestId("bot-sandbox-idle-timeout")).toHaveValue("300");
  await page.getByTestId("bot-form").getByRole("button", { name: "Cancel" }).click();
});

test("delete threads and bots: confirmation dialogs, sidebar/header/edit-modal triggers & clean navigation", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botA = `DeleteBot A ${tag}`;
  const botB = `DeleteBot B ${tag}`;

  await page.goto("/");
  await createBotViaUi(page, isMobile, botA);
  await createBotViaUi(page, isMobile, botB);

  // Send a message in Thread 1 of Bot B
  await page.getByTestId("chat-input").fill("First thread message");
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("chat-msg-assistant").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  // Create Thread 2 inside Bot B and wait until the fresh empty thread is selected
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await page.getByTestId("drawer-new-thread-btn").click();
  } else {
    await page.getByTestId("new-thread-btn").click();
  }
  await expect(page.getByTestId("chat-msg-user")).toHaveCount(0, { timeout: 10_000 });
  await page.getByTestId("chat-input").fill("Second thread message");
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("chat-msg-user").first()).toContainText("Second thread message", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("chat-msg-assistant").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  // 1. Delete active Thread 2 via ChatPanel header delete button
  await page.getByTestId("chat-delete-thread-btn").click();
  await expect(page.getByTestId("delete-thread-dialog")).toBeVisible();
  await page.getByTestId("confirm-delete-thread-btn").click();
  await expect(page.getByTestId("delete-thread-dialog")).toHaveCount(0, { timeout: 10_000 });

  // Active view falls back to Thread 1 containing "First thread message"
  await expect(page.getByTestId("chat-timeline")).toContainText("First thread message", {
    timeout: 10_000,
  });

  // 2. Delete remaining Thread 1 via sidebar / mobile drawer delete button
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await page.locator('[data-testid^="drawer-delete-thread-btn-"]').first().click();
  } else {
    await page.locator('[data-testid^="delete-thread-btn-"]').first().click();
  }
  await expect(page.getByTestId("delete-thread-dialog")).toBeVisible();
  await page.getByTestId("confirm-delete-thread-btn").click();
  await expect(page.getByTestId("delete-thread-dialog")).toHaveCount(0, { timeout: 10_000 });
  await expect(page.getByTestId("chat-timeline")).toContainText(`Start a conversation with ${botB}`, {
    timeout: 10_000,
  });
  await expect(page.getByTestId("chat-delete-thread-btn")).toHaveCount(0);

  // 3. Delete Bot B from Edit Bot modal
  await openEditBotDialog(page, isMobile, botB);
  await page.getByTestId("bot-form-delete-btn").click();
  await expect(page.getByTestId("delete-bot-dialog")).toBeVisible();
  await page.getByTestId("confirm-delete-bot-btn").click();
  await expect(page.getByTestId("delete-bot-dialog")).toHaveCount(0, { timeout: 10_000 });

  // Bot B is gone and active bot switches cleanly
  await expect(page.getByTestId("active-bot-name")).not.toHaveText(botB, { timeout: 10_000 });
  await assertNoHorizontalOverflow(page);

  // 4. Delete Bot A directly from sidebar / mobile drawer
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
  }
  await page.getByRole("button", { name: `Delete ${botA}` }).click();
  await expect(page.getByTestId("delete-bot-dialog")).toBeVisible();
  await page.getByTestId("confirm-delete-bot-btn").click();
  await expect(page.getByTestId("delete-bot-dialog")).toHaveCount(0, { timeout: 10_000 });
  await expect(page.getByRole("button", { name: `Delete ${botA}` })).toHaveCount(0, {
    timeout: 10_000,
  });
  await assertNoHorizontalOverflow(page);
});
