import fs from "node:fs";
import {
  assertNoHorizontalOverflow,
  captureVerificationScreenshot,
  expect,
  test,
} from "./fixtures";

test("smoke: server health, workspace shell, layout guardrails and screenshot", async ({
  page,
  request,
}, testInfo) => {
  const health = await request.get("/api/health");
  expect(health.status()).toBe(200);
  const body = await health.json();
  expect(body.status).toBe("ok");
  expect(body.emulator_mode).toBe(true);
  expect(body.dev_no_auth).toBe(true);

  // Verify PWA manifest and icons are served cleanly (including from rust-embed release binary)
  const manifestRes = await request.get("/manifest.webmanifest");
  expect(manifestRes.status()).toBe(200);
  const manifest = await manifestRes.json();
  expect(manifest.short_name).toBe("kbots");
  expect(manifest.display).toBe("standalone");

  const iconRes = await request.get("/icon-192.png");
  expect(iconRes.status()).toBe(200);

  await page.goto("/");
  await expect(page.getByTestId("theme-toggle-btn")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  const shotPath = await captureVerificationScreenshot(page, testInfo, "smoke-home");
  expect(fs.existsSync(shotPath)).toBe(true);
  expect(fs.statSync(shotPath).size).toBeGreaterThan(1000);

  // Verify overflow guardrail actually catches horizontal overflow
  await page.evaluate(() => {
    const el = document.createElement("div");
    el.id = "__overflow_probe__";
    el.style.width = "5000px";
    el.style.height = "1px";
    document.body.appendChild(el);
  });
  await expect(assertNoHorizontalOverflow(page)).rejects.toThrow(/Horizontal overflow/);
  await page.evaluate(() => document.getElementById("__overflow_probe__")?.remove());
  await assertNoHorizontalOverflow(page);
});

test("desktop sidebar collapse moves toggle icon to the start of the topbar", async ({
  page,
}, testInfo) => {
  test.skip(testInfo.project.name.includes("mobile"), "Desktop sidebar is hidden on mobile");

  await page.goto("/");
  const sidebar = page.getByTestId("desktop-sidebar");
  const topbar = page.getByTestId("workspace-topbar");
  const appIcon = page.getByTestId("sidebar-app-icon");
  const toggleBtn = page.getByTestId("sidebar-toggle-btn");

  await expect(sidebar).toBeVisible();
  await expect(sidebar.getByTestId("sidebar-toggle-btn")).toBeVisible();
  await expect(topbar.getByTestId("sidebar-toggle-btn")).toHaveCount(0);
  await expect(toggleBtn).toHaveAttribute("aria-label", "Collapse sidebar");

  await toggleBtn.click();

  // Wait for width transition to settle
  await expect
    .poll(async () => (await sidebar.boundingBox())?.width ?? 0)
    .toBeLessThanOrEqual(60);

  // Toggle button moves out of the collapsed sidebar and into the start of the topbar
  await expect(sidebar.getByTestId("sidebar-toggle-btn")).toHaveCount(0);
  const topbarToggle = topbar.getByTestId("sidebar-toggle-btn");
  await expect(topbarToggle).toBeVisible();
  await expect(topbarToggle).toHaveAttribute("aria-label", "Expand sidebar");

  const sidebarBox = await sidebar.boundingBox();
  const topbarBox = await topbar.boundingBox();
  const iconBox = await appIcon.boundingBox();
  const toggleBox = await topbarToggle.boundingBox();

  expect(sidebarBox).not.toBeNull();
  expect(topbarBox).not.toBeNull();
  expect(iconBox).not.toBeNull();
  expect(toggleBox).not.toBeNull();

  // App icon stays centered within collapsed sidebar
  expect(iconBox!.x).toBeGreaterThanOrEqual(sidebarBox!.x);
  expect(iconBox!.x + iconBox!.width).toBeLessThanOrEqual(sidebarBox!.x + sidebarBox!.width);

  // Expand button sits at the beginning of the topbar
  expect(toggleBox!.x).toBeGreaterThanOrEqual(topbarBox!.x);
  expect(toggleBox!.x).toBeLessThanOrEqual(topbarBox!.x + 32);
  expect(toggleBox!.y).toBeGreaterThanOrEqual(topbarBox!.y);
  expect(toggleBox!.y + toggleBox!.height).toBeLessThanOrEqual(topbarBox!.y + topbarBox!.height);

  await assertNoHorizontalOverflow(page);

  await topbarToggle.click();
  await expect(sidebar.getByTestId("sidebar-toggle-btn")).toHaveAttribute(
    "aria-label",
    "Collapse sidebar",
  );
  await expect(topbar.getByTestId("sidebar-toggle-btn")).toHaveCount(0);
});
