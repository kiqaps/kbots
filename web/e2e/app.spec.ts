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
  await page.fill("#bot-name", name);
  await page.fill("#bot-desc", "Automated E2E verification bot");
  await page.selectOption("#bot-harness", "emulator");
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

  // Send prompt that invokes internal MCP tools (memory_write + notify_user)
  const alertTitle = `Deploy Alert ${tag}`;
  const prompt = `Save memory [call:kbots.memory_write key="release_tag" content="kbots-v1-ready"] and notify [call:kbots.notify_user title="${alertTitle}" body="All systems nominal"]`;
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

  // Test Stop / Cancel on slow turn
  await page.getByTestId("chat-input").fill("Run slow task [simulate:slow ms=10000]");
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("chat-stop-btn")).toBeVisible({ timeout: 10_000 });
  await page.getByTestId("chat-stop-btn").click();
  await expect(page.getByTestId("msg-cancelled-badge")).toBeVisible({ timeout: 15_000 });

  // Verify Memory panel shows bot-saved memory + UI memory creation
  if (isMobile) {
    await page.getByTestId("mobile-tab-routines").click();
    await page.getByTestId("mobile-subtab-memory").click();
  } else {
    await page.getByTestId("right-tab-memory").click();
  }
  await expect(page.getByTestId("memory-list")).toContainText("release_tag", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("memory-list")).toContainText("kbots-v1-ready");

  // Search memory
  await page.getByTestId("memory-search-input").fill("kbots-v1-ready");
  await expect(page.getByTestId("memory-list")).toContainText("release_tag");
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

  // 1. Docker unreachable -> warning shown, quick switch to Emulator Cua works
  await page.goto("/");
  await openNewBotDialog(page, isMobile);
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
  await assertNoHorizontalOverflow(page);
});

const MOCK_HARNESS_PROBES = [
  {
    kind: "emulator",
    name: "kbots-emu-acp",
    preset: null,
    display_name: "Emulator ACP",
    default_command: null,
    default_args: null,
    docs_url: null,
    min_version: null,
    version_warning: null,
    available: true,
    binary_path: "/usr/local/bin/kbots",
    version: "1.0.1",
    protocol_version: 1,
    agent_name: "kbots-emu-acp",
    message: "Deterministic local ACP v1 emulator",
  },
  {
    kind: "acp",
    name: "omp",
    preset: "omp",
    display_name: "Oh My Pi (omp.sh)",
    default_command: "omp",
    default_args: ["acp"],
    docs_url: "https://omp.sh",
    min_version: null,
    version_warning: null,
    available: true,
    binary_path: "/usr/local/bin/omp",
    version: "0.9.1",
    protocol_version: 1,
    agent_name: "omp",
    message: "ACP v1 handshake succeeded",
  },
  {
    kind: "acp",
    name: "opencode",
    preset: "opencode",
    display_name: "OpenCode (v2+)",
    default_command: "opencode",
    default_args: ["acp"],
    docs_url: "https://opencode.ai",
    min_version: "2.0.0",
    version_warning:
      "Detected OpenCode (v2+) version 1.4.2, which is below minimum supported version 2.0.0. Upgrade at https://opencode.ai.",
    available: false,
    binary_path: "/usr/local/bin/opencode",
    version: "1.4.2",
    protocol_version: null,
    agent_name: null,
    message:
      "Detected OpenCode (v2+) version 1.4.2, which is below minimum supported version 2.0.0. Upgrade at https://opencode.ai.",
  },
  {
    kind: "acp",
    name: "acp",
    preset: null,
    display_name: "Server Default ACP",
    default_command: "omp",
    default_args: ["acp"],
    docs_url: "https://omp.sh",
    min_version: null,
    version_warning: null,
    available: true,
    binary_path: "/usr/local/bin/omp",
    version: "0.9.1",
    protocol_version: 1,
    agent_name: "omp",
    message: "ACP v1 handshake succeeded",
  },
];

async function openEditBotDialog(page: Page, isMobile: boolean, botName: string) {
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
  }
  await page.getByRole("button", { name: `Edit ${botName}` }).first().click();
  await expect(page.getByTestId("bot-form")).toBeVisible();
}

test("bot form dialog: configure ACP presets (omp, opencode, custom), env vars, test connection & edit hydration", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `AcpPresetBot ${tag}`;

  const probePayloads: unknown[] = [];

  await page.route("**/api/system/harnesses", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(MOCK_HARNESS_PROBES),
    });
  });

  await page.route("**/api/system/harnesses/probe", async (route) => {
    const reqJson = route.request().postDataJSON();
    probePayloads.push(reqJson);
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        kind: "acp",
        name: reqJson.preset ?? "acp",
        preset: reqJson.preset ?? null,
        display_name: "Oh My Pi (omp.sh)",
        default_command: reqJson.command,
        default_args: reqJson.args,
        docs_url: "https://omp.sh",
        min_version: null,
        version_warning: null,
        available: true,
        binary_path: "/usr/local/bin/omp",
        version: "0.9.1",
        protocol_version: 1,
        agent_name: "omp",
        message: "ACP v1 handshake succeeded",
      }),
    });
  });

  await page.goto("/");
  await openNewBotDialog(page, isMobile);

  await page.fill("#bot-name", botName);
  await page.selectOption("#bot-harness", "acp");
  await page.selectOption("#bot-sandbox", "emulator_cua");

  await expect(page.getByTestId("acp-config-section")).toBeVisible();
  await expect(page.getByTestId("acp-preset-omp")).toContainText("Ready");
  await expect(page.getByTestId("acp-preset-opencode")).toContainText("Upgrade");

  // Selecting opencode shows the < 2.0.0 upgrade warning
  await page.getByTestId("acp-preset-opencode").click();
  await expect(page.getByTestId("acp-preset-warning")).toBeVisible();
  await expect(page.getByTestId("acp-preset-warning")).toContainText("2.0.0");

  // Select omp, customize args & env var, run Test Connection
  await page.getByTestId("acp-preset-omp").click();
  await expect(page.getByTestId("acp-preset-ready")).toBeVisible();
  await page.getByTestId("acp-advanced-toggle").click();
  await expect(page.getByTestId("acp-command-input")).toHaveValue("omp");
  await expect(page.getByTestId("acp-args-input")).toHaveValue("acp");

  await page.getByTestId("acp-args-input").fill("acp --verbose");
  await page.getByTestId("acp-add-env-btn").click();
  const envRow = page.getByTestId("acp-env-row").first();
  await envRow.getByLabel("Environment variable key").fill("OMP_API_KEY");
  await envRow.getByLabel("Environment variable value").fill("sk-test-secret");

  await page.getByTestId("acp-test-connection-btn").click();
  await expect(page.getByTestId("acp-probe-result")).toContainText("Connected to omp v0.9.1");
  await expect(page.getByTestId("acp-probe-result")).toContainText("ACP v1");
  expect(probePayloads[0]).toEqual({
    preset: "omp",
    command: "omp",
    args: ["acp", "--verbose"],
    env: { OMP_API_KEY: "sk-test-secret" },
  });

  await assertNoHorizontalOverflow(page);

  // Save bot
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("active-bot-name")).toHaveText(botName);

  // Re-open Edit dialog and verify saved preset, args, and masked env var hydrate accurately
  await openEditBotDialog(page, isMobile, botName);
  await expect(page.getByTestId("acp-preset-omp")).toHaveAttribute("aria-checked", "true");
  await expect(page.getByTestId("acp-command-input")).toHaveValue("omp");
  await expect(page.getByTestId("acp-args-input")).toHaveValue("acp --verbose");
  const hydratedEnvRow = page.getByTestId("acp-env-row").first();
  await expect(hydratedEnvRow.getByLabel("Environment variable key")).toHaveValue("OMP_API_KEY");
  await expect(hydratedEnvRow.getByLabel("Environment variable value")).toHaveAttribute(
    "type",
    "password",
  );

  // Switch to Custom preset, save via PATCH, and verify hydration
  await page.getByTestId("acp-preset-custom").click();
  await page.getByTestId("acp-command-input").fill("/usr/local/bin/my-acp");
  await page.getByTestId("acp-args-input").fill("--stdio --fast");
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("bot-form")).toHaveCount(0);

  await openEditBotDialog(page, isMobile, botName);
  await expect(page.getByTestId("acp-preset-custom")).toHaveAttribute("aria-checked", "true");
  await expect(page.getByTestId("acp-command-input")).toHaveValue("/usr/local/bin/my-acp");
  await expect(page.getByTestId("acp-args-input")).toHaveValue("--stdio --fast");
  await page.getByTestId("bot-form").getByRole("button", { name: "Cancel" }).click();

  // Verify legacy bot with empty harness_config `{}` hydrates as Server Default
  const legacyName = `LegacyAcpBot ${tag}`;
  const createResp = await page.request.post("/api/bots", {
    data: {
      name: legacyName,
      harness_type: "acp",
      harness_config: {},
      sandbox_provider: "emulator_cua",
    },
  });
  expect(createResp.ok()).toBe(true);
  await page.reload();
  await openEditBotDialog(page, isMobile, legacyName);
  await expect(page.getByTestId("acp-preset-default")).toHaveAttribute("aria-checked", "true");
  await page.getByTestId("bot-form").getByRole("button", { name: "Cancel" }).click();

  // Verify System Settings probe cards render omp, opencode (<2.0 warning), server default & emulator
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
    await page.getByTestId("mobile-settings-system").click();
  } else {
    await page.getByTestId("nav-system").click();
  }
  await expect(page.getByTestId("harness-probe-card-omp")).toContainText("Oh My Pi (omp.sh)");
  await expect(page.getByTestId("harness-probe-card-omp")).toContainText("v0.9.1");
  await expect(page.getByTestId("harness-probe-card-omp")).toContainText("/usr/local/bin/omp");
  await expect(page.getByTestId("harness-probe-card-opencode")).toContainText("Upgrade Required");
  await expect(page.getByTestId("harness-probe-card-opencode")).toContainText("1.4.2");
  await expect(page.getByTestId("harness-probe-card-opencode")).toContainText("https://opencode.ai");
  await expect(page.getByTestId("harness-probe-card-acp")).toContainText("Server Default ACP");
  await expect(page.getByTestId("harness-probe-card-emulator")).toContainText("Emulator ACP");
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
  await page.selectOption("#bot-harness", "emulator");
  await page.selectOption("#bot-sandbox", "none");
  await expect(page.getByTestId("sandbox-disabled-info")).toBeVisible();
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();

  await expect(page.getByTestId("active-bot-name")).toHaveText(botName);

  // Chat turn & memory_write succeed without Computer
  await page
    .getByTestId("chat-input")
    .fill('Save note [call:kbots.memory_write key="no_computer_key" content="works_without_sandbox"]');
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
  await page.selectOption("#bot-harness", "emulator");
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
