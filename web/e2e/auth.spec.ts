import fs from "node:fs";
import {
  assertNoHorizontalOverflow,
  captureVerificationScreenshot,
  expect,
  test,
} from "./fixtures";

test("auth lifecycle: owner setup, member creation, login, RBAC enforcement & password change", async ({
  page,
  request,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");

  // 1. Health & unauthenticated API guard
  const health = await request.get("/api/health");
  expect(health.status()).toBe(200);
  const body = await health.json();
  expect(body.status).toBe("ok");
  expect(body.emulator_mode).toBe(true);
  expect(body.dev_no_auth).toBe(false);

  const unauthBots = await request.get("/api/bots");
  expect(unauthBots.status()).toBe(401);

  // 2. Auto-redirect to /setup on empty DB
  await page.goto("/");
  await expect(page).toHaveURL(/\/setup$/);
  await expect(page.getByTestId("setup-form")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  const setupShot = await captureVerificationScreenshot(page, testInfo, "auth-setup");
  expect(fs.statSync(setupShot).size).toBeGreaterThan(1000);

  // 3. Complete Owner Setup
  await page.fill("#setup-ws", "Acme Ops");
  await page.fill("#setup-name", "Ada Owner");
  await page.fill("#setup-email", "owner@acme.local");
  await page.fill("#setup-pw", "OwnerPass123!");
  await page.getByTestId("setup-form").locator('button[type="submit"]').click();

  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByTestId("theme-toggle-btn")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  // 4. Owner navigates to System Settings -> sees Workspace Members section -> creates member
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
    await page.getByTestId("mobile-settings-system").click();
  } else {
    await page.getByTestId("nav-system").click();
  }

  await page.getByTestId("system-settings-tab-members").click();
  await expect(page.getByTestId("workspace-users-section")).toBeVisible();
  await page
    .getByTestId("workspace-users-section")
    .getByPlaceholder("teammate@example.com")
    .fill("member@acme.local");
  await page
    .getByTestId("workspace-users-section")
    .getByPlaceholder("Display Name")
    .fill("Alex Member");
  await page
    .getByTestId("workspace-users-section")
    .locator('button[type="submit"]')
    .click();

  await expect(page.getByTestId("member-initial-password-banner")).toBeVisible();
  const initialPassword = (
    await page.getByTestId("member-initial-password").textContent()
  )?.trim();
  expect(initialPassword && initialPassword.length >= 8).toBe(true);

  // 5. Logout as Owner
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await page.getByTestId("drawer-logout-btn").click();
  } else {
    await page.getByTestId("logout-btn").click();
  }
  await expect(page).toHaveURL(/\/login$/);
  await expect(page.getByTestId("login-form")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  const loginShot = await captureVerificationScreenshot(page, testInfo, "auth-login");
  expect(fs.statSync(loginShot).size).toBeGreaterThan(1000);

  // 6. Login as Member with initial password
  await page.fill("#login-email", "member@acme.local");
  await page.fill("#login-pw", initialPassword!);
  await page.getByTestId("login-form").locator('button[type="submit"]').click();
  await expect(page).toHaveURL(/\/$/);

  // 7. Member navigates to System Settings -> Users section hidden, API returns 403, password change works
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
    await page.getByTestId("mobile-settings-system").click();
  } else {
    await page.getByTestId("nav-system").click();
  }
  await expect(page.getByTestId("system-settings-tab-providers")).toHaveCount(0);
  await expect(page.getByTestId("system-settings-tab-logs")).toHaveCount(0);
  await expect(page.getByTestId("system-settings-tab-members")).toHaveCount(0);
  await expect(page.getByTestId("workspace-users-section")).toHaveCount(0);
  await page.getByTestId("system-settings-tab-password").click();
  await expect(page.getByTestId("change-password-form")).toBeVisible();

  // Verify API enforces 403 for member on owner-only endpoints (using authenticated page context)
  const usersRes = await page.request.get("/api/workspace/users");
  expect(usersRes.status()).toBe(403);

  const stdioRes = await page.request.post("/api/integrations", {
    data: {
      kind: "mcp_stdio",
      name: "Forbidden Stdio",
      config: { command: "echo", args: [] },
    },
  });
  expect(stdioRes.status()).toBe(403);

  // Change password as member
  await page
    .getByTestId("change-password-form")
    .getByPlaceholder("Current password")
    .fill(initialPassword!);
  await page
    .getByTestId("change-password-form")
    .getByPlaceholder("New password (min 8 chars)")
    .fill("MemberNewPass999!");
  await page.getByTestId("change-password-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("change-password-success")).toBeVisible();

  await assertNoHorizontalOverflow(page);
  const memberSettingsShot = await captureVerificationScreenshot(
    page,
    testInfo,
    "auth-member-settings",
  );
  expect(fs.statSync(memberSettingsShot).size).toBeGreaterThan(1000);

  // 8. Member opens Integrations -> Add Integration -> mcp_stdio option is hidden
  if (isMobile) {
    await page.getByTestId("mobile-settings-integrations").click();
  } else {
    await page.getByTestId("nav-integrations").click();
  }
  await expect(page.getByTestId("integrations-page")).toBeVisible();
  await page.getByTestId("add-integration-btn").click();
  const kindOptions = await page
    .getByTestId("integration-kind-select")
    .locator("option")
    .evaluateAll((opts) => opts.map((o) => (o as HTMLOptionElement).value));
  expect(kindOptions).not.toContain("mcp_stdio");
  expect(kindOptions).toContain("slack");
  expect(kindOptions).toContain("github");
  expect(kindOptions).toContain("mcp_http");
});
