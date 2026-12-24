import { test, expect, Page } from "@playwright/test";
import { FRIEND, signInFriend } from "../helpers/friend";

const dialog = (page: Page) => page.locator(".modal.modal-open");
const row = (page: Page, text: string) => page.getByRole("row").filter({ hasText: text });

test.describe("Settings", () => {
  test("revoking an S3 key asks first", async ({ page, request }) => {
    for (const key of await (await request.get("/api/v1/s3/credentials")).json()) {
      if (key.label === "e2e key") await request.delete(`/api/v1/s3/credentials/${key.id}`);
    }
    const created = await request.post("/api/v1/s3/credentials", { data: { label: "e2e key" } });
    expect(created.ok()).toBeTruthy();
    await page.goto("/settings/account");
    await row(page, "e2e key").getByRole("button", { name: "Revoke" }).click();
    await dialog(page).getByRole("button", { name: "Cancel" }).click();
    await expect(row(page, "e2e key")).toBeVisible();
    await row(page, "e2e key").getByRole("button", { name: "Revoke" }).click();
    await dialog(page).getByRole("button", { name: "Revoke" }).click();
    await expect(row(page, "e2e key")).toHaveCount(0);
  });

  test("the last dashboard tile stays on", async ({ page, request }) => {
    const before = (await (await request.get("/api/auth/me")).json()).preferences?.dashboard_tiles ?? [];
    await request.put("/api/v1/auth/me/preferences", { data: { dashboard_tiles: ["files"] } });
    await page.goto("/settings/preferences");
    const tiles = page.locator(".card").filter({ hasText: "Dashboard tiles" }).locator("input[type=checkbox]");
    await expect(tiles.first()).toBeVisible();
    await expect(page.locator(".card").filter({ hasText: "Dashboard tiles" }).locator("input:checked")).toHaveCount(1);
    await expect(page.locator(".card").filter({ hasText: "Dashboard tiles" }).locator("input:checked")).toBeDisabled();
    await request.put("/api/v1/auth/me/preferences", { data: { dashboard_tiles: before } });
  });

  test("role changes ask first and the user menu is not cut off", async ({ page, request, baseURL }) => {
    await (await signInFriend(request, baseURL!)).dispose();
    await page.goto("/settings/users");
    await row(page, FRIEND).getByRole("button", { name: "..." }).click();
    const last = row(page, FRIEND).getByText("Delete account");
    await expect(last).toBeInViewport({ ratio: 1 });
    await row(page, FRIEND).getByText("Promote to admin").click();
    await expect(dialog(page)).toContainText(`${FRIEND} will be able to manage`);
    await dialog(page).getByRole("button", { name: "Continue" }).click();
    await expect(row(page, FRIEND).locator(".badge-primary")).toHaveText("Admin");
    await row(page, FRIEND).getByRole("button", { name: "..." }).click();
    await row(page, FRIEND).getByText("Demote to user").click();
    await dialog(page).getByRole("button", { name: "Continue" }).click();
    await expect(row(page, FRIEND).locator(".badge-primary")).toHaveCount(0);
  });

  test("an invite shows until when it is valid", async ({ page, request }) => {
    const created = await request.post("/api/admin/invites", { data: { comment: "e2e invite", expires_in_hours: 72 } });
    const invite = await created.json();
    await page.goto("/settings/users");
    await expect(row(page, "e2e invite").first()).toContainText(/Active\s*until \d{4}-\d{2}-\d{2} \d{2}:\d{2}/);
    await request.delete(`/api/admin/invites/${invite.id}`);
  });
});
