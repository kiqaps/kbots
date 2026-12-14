import fs from "node:fs";
import {
  assertNoHorizontalOverflow,
  captureVerificationScreenshot,
  expect,
  test,
} from "./fixtures";

test("auth-mode baseline: server boots without --dev-no-auth on isolated DB", async ({
  page,
  request,
}, testInfo) => {
  const health = await request.get("/api/health");
  expect(health.status()).toBe(200);
  const body = await health.json();
  expect(body.status).toBe("ok");
  expect(body.emulator_mode).toBe(true);
  expect(body.dev_no_auth).toBe(false);

  await page.goto("/");
  await assertNoHorizontalOverflow(page);

  const shotPath = await captureVerificationScreenshot(page, testInfo, "auth-baseline");
  expect(fs.existsSync(shotPath)).toBe(true);
  expect(fs.statSync(shotPath).size).toBeGreaterThan(1000);
});
