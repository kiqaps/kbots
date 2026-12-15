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

test("desktop sidebar collapse keeps app icon and expand button separated", async ({
  page,
}, testInfo) => {
  test.skip(testInfo.project.name.includes("mobile"), "Desktop sidebar is hidden on mobile");

  await page.goto("/");
  const sidebar = page.getByTestId("desktop-sidebar");
  const appIcon = page.getByTestId("sidebar-app-icon");
  const toggleBtn = page.getByTestId("sidebar-toggle-btn");

  await expect(sidebar).toBeVisible();
  await expect(toggleBtn).toHaveAttribute("aria-label", "Collapse sidebar");

  await toggleBtn.click();
  await expect(toggleBtn).toHaveAttribute("aria-label", "Expand sidebar");

  // Wait for width transition to settle
  await expect
    .poll(async () => (await sidebar.boundingBox())?.width ?? 0)
    .toBeLessThanOrEqual(60);

  const sidebarBox = await sidebar.boundingBox();
  const iconBox = await appIcon.boundingBox();
  const toggleBox = await toggleBtn.boundingBox();

  expect(sidebarBox).not.toBeNull();
  expect(iconBox).not.toBeNull();
  expect(toggleBox).not.toBeNull();

  // Neither icon should overflow the collapsed sidebar horizontally
  expect(iconBox!.x).toBeGreaterThanOrEqual(sidebarBox!.x);
  expect(iconBox!.x + iconBox!.width).toBeLessThanOrEqual(sidebarBox!.x + sidebarBox!.width);
  expect(toggleBox!.x).toBeGreaterThanOrEqual(sidebarBox!.x);
  expect(toggleBox!.x + toggleBox!.width).toBeLessThanOrEqual(sidebarBox!.x + sidebarBox!.width);

  // Bounding boxes must not overlap
  const overlaps =
    iconBox!.x < toggleBox!.x + toggleBox!.width &&
    iconBox!.x + iconBox!.width > toggleBox!.x &&
    iconBox!.y < toggleBox!.y + toggleBox!.height &&
    iconBox!.y + iconBox!.height > toggleBox!.y;
  expect(overlaps).toBe(false);

  await assertNoHorizontalOverflow(page);

  await toggleBtn.click();
  await expect(toggleBtn).toHaveAttribute("aria-label", "Collapse sidebar");
});
