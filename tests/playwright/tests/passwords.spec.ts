import { test, expect, Page, APIRequestContext } from "@playwright/test";
import { randomBytes, randomUUID } from "crypto";
import { readFileSync } from "fs";
import path from "path";

const MASTER = "correct horse battery";
const SAMPLES = path.join(
  __dirname,
  "../../../crates/uncloud-web/tests/data"
);

function vaultName(): string {
  return `vault-${randomUUID().slice(0, 8)}.kdbx`;
}

async function signIn(page: Page) {
  await page.getByPlaceholder("Enter your username").fill("e2euser");
  await page.getByPlaceholder("Enter your password").fill("TestPassword123!");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.waitForURL(/\/$/, { timeout: 15000 });
}

async function createVault(page: Page): Promise<string> {
  const name = vaultName();
  await page.goto("/passwords");
  await page.getByRole("button", { name: "Create New Vault" }).click();
  const modal = page.locator(".modal.modal-open");
  await modal.locator('input[type="text"]').fill(name);
  await modal.getByPlaceholder("Enter master password").fill(MASTER);
  await modal.getByPlaceholder("Confirm master password").fill(MASTER);
  await modal.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page.getByRole("heading", { name })).toBeVisible({
    timeout: 30000,
  });
  return name;
}

async function unlock(page: Page, name: string, password = MASTER) {
  const field = page.getByLabel(`Master password for ${name}`);
  await field.fill(password);
  await field.press("Enter");
}

async function addEntry(page: Page, fields: Record<string, string>) {
  await page.getByRole("button", { name: "+ New Entry" }).click();
  const modal = page.locator(".modal.modal-open");
  for (const [label, value] of Object.entries(fields)) {
    await modal.getByLabel(label, { exact: true }).fill(value);
  }
  await modal.getByRole("button", { name: "Create", exact: true }).click();
  await expect(modal).toBeHidden();
}

async function save(page: Page) {
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Saved", exact: true })
  ).toBeVisible({ timeout: 30000 });
}

async function fileId(
  request: APIRequestContext,
  name: string
): Promise<string> {
  const files = await (await request.get("/api/files")).json();
  const file = files.find((f: any) => f.name === name);
  expect(file, `${name} should be stored`).toBeTruthy();
  return file.id;
}

test.describe("Passwords", () => {
  test("an entry survives save, lock and unlock", async ({ page }) => {
    const name = await createVault(page);
    await addEntry(page, {
      Title: "Example mail",
      Username: "someone",
      "One-time password (TOTP)": "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
      Password: "first-secret",
      URL: "example.org",
    });
    await expect(page.getByText("unsaved", { exact: true })).toBeVisible();
    await save(page);

    await page.getByRole("button", { name: "Lock", exact: true }).click();
    await unlock(page, name, "wrong password");
    await expect(page.locator(".alert-error")).toBeVisible({ timeout: 30000 });
    await unlock(page, name);

    await page.getByRole("button", { name: /Example mail/ }).click();
    await expect(page.getByText("first-secret")).toBeHidden();
    await page.getByRole("button", { name: "Show Password" }).click();
    await expect(page.getByText("first-secret")).toBeVisible();
    await expect(page.getByText(/^\d{6}$/)).toBeVisible();
    await expect(page.getByRole("link", { name: "example.org" })).toHaveAttribute(
      "href",
      "https://example.org"
    );
  });

  test("a deleted entry goes to the recycle bin and can be restored", async ({
    page,
  }) => {
    await createVault(page);
    await addEntry(page, { Title: "Old account" });
    await page.getByRole("button", { name: "Delete", exact: true }).click();
    await page
      .locator(".modal.modal-open")
      .getByRole("button", { name: "Delete", exact: true })
      .click();
    await expect(page.getByText("0 entries")).toBeVisible();

    await page.locator("ul.menu a", { hasText: "Recycle Bin" }).click();
    await page.getByRole("button", { name: /Old account/ }).click();
    await page.getByRole("button", { name: "Restore" }).click();
    await page.locator("ul.menu a", { hasText: "All entries" }).click();
    await expect(page.getByText("1 entry", { exact: true })).toBeVisible();
  });

  test("leaving a changed form asks first", async ({ page }) => {
    await createVault(page);
    await addEntry(page, { Title: "First", Username: "one" });
    await addEntry(page, { Title: "Second", Username: "two" });
    await page.getByRole("button", { name: "Edit", exact: true }).click();
    await expect(page.getByLabel("Username", { exact: true })).toHaveValue("two");
    await page.getByLabel("Username", { exact: true }).fill("changed");
    await page.getByRole("button", { name: /^First/ }).click();

    const modal = page.locator(".modal.modal-open");
    await expect(modal).toContainText("Discard changes?");
    await modal.getByRole("button", { name: "Cancel" }).click();
    await expect(page.getByLabel("Username", { exact: true })).toHaveValue(
      "changed"
    );
    await page.getByRole("button", { name: "Apply" }).click();
    await expect(page.getByRole("button", { name: /^Second/ })).toContainText(
      "changed"
    );
  });

  test("changes made elsewhere are not overwritten silently", async ({
    page,
    request,
  }) => {
    const name = await createVault(page);
    const id = await fileId(request, name);
    const other = readFileSync(path.join(SAMPLES, "kdbx41.kdbx"));
    const replaced = await request.post(`/api/files/${id}/content`, {
      multipart: {
        file: { name, mimeType: "application/octet-stream", buffer: other },
      },
    });
    expect(replaced.ok()).toBeTruthy();

    await addEntry(page, { Title: "Mine" });
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.locator(".alert-warning")).toContainText(
      "changed somewhere else",
      { timeout: 30000 }
    );
    const stored = await request.get(`/api/files/${id}/download`);
    expect(Buffer.from(await stored.body()).equals(other)).toBeTruthy();

    await page.getByRole("button", { name: "Overwrite" }).click();
    await expect(
      page.getByRole("button", { name: "Saved", exact: true })
    ).toBeVisible({ timeout: 30000 });
  });

  test("an older KDBX 3 vault opens and is converted on save", async ({
    page,
    request,
  }) => {
    const name = vaultName();
    const upload = await request.post("/api/uploads/simple", {
      multipart: {
        file: {
          name,
          mimeType: "application/octet-stream",
          buffer: readFileSync(path.join(SAMPLES, "kdbx3.kdbx")),
        },
      },
    });
    const { id } = await upload.json();
    await request.post("/api/vault-recents", {
      data: { file_id: id, file_name: name },
    });

    await page.goto("/passwords");
    await unlock(page, name, "demopass");
    await expect(page.locator(".alert-info")).toContainText("older", {
      timeout: 60000,
    });
    await addEntry(page, { Title: "Added after conversion" });
    await save(page);
    await page.getByRole("button", { name: "Lock", exact: true }).click();
    await unlock(page, name, "demopass");
    await expect(
      page.getByRole("button", { name: /Added after conversion/ })
    ).toBeVisible({ timeout: 30000 });
    await expect(page.locator(".alert-info")).toBeHidden();
  });

  test("opening a second vault saves and locks the first", async ({ page }) => {
    const second = await createVault(page);
    await page.getByRole("button", { name: "Lock", exact: true }).click();
    const first = await createVault(page);
    await addEntry(page, { Title: "Kept" });

    await page.locator('a[href="/"]').first().click();
    await page.getByText(second).first().dblclick();
    const modal = page.locator(".modal.modal-open");
    await expect(modal).toContainText("Save before locking?");
    await modal.getByRole("button", { name: "Save and lock" }).click();
    await unlock(page, second);
    await expect(page.getByRole("heading", { name: second })).toBeVisible({
      timeout: 30000,
    });

    await page.getByRole("button", { name: "Lock", exact: true }).click();
    await unlock(page, first);
    await expect(page.getByRole("button", { name: /Kept/ })).toBeVisible({
      timeout: 30000,
    });
  });

  test("idle lock hides entries even while a save is stalled", async ({ page }) => {
    await page.clock.install();
    const name = await createVault(page);
    await addEntry(page, { Title: "Recover after timeout" });
    await page.route("**/content?expected_checksum=*", () => {});
    const upload = page.waitForRequest(/content\?expected_checksum=/);
    await page.clock.fastForward(6 * 60 * 1000);
    await upload;
    await expect(page.getByText("Vault locked. Saving changes…")).toBeVisible();
    await expect(page.getByRole("heading", { name })).toBeHidden();
    await expect(page.getByText("Recover after timeout")).toHaveCount(0);
    await page.clock.fastForward(16000);
    await expect(page.getByText(/Saving timed out/)).toBeVisible();
    await page.getByPlaceholder("Master password", { exact: true }).fill(MASTER);
    await page.getByRole("button", { name: "Unlock", exact: true }).click();
    await expect(page.getByRole("button", { name: /Recover after timeout/ })).toBeVisible();
    await page.unroute("**/content?expected_checksum=*");
    await save(page);
  });

  test("a save that arrives after the timeout is not taken for somebody else's", async ({ page }) => {
    await page.clock.install();
    const name = await createVault(page);
    await addEntry(page, { Title: "Slow line" });
    await page.route("**/content?expected_checksum=*", (route) => route.fetch().then(() => {}));
    const arrived = page.waitForRequest(/content\?expected_checksum=/);
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await arrived;
    await page.waitForTimeout(1500);
    await page.clock.fastForward(16000);
    await expect(page.getByText(/Saving timed out/)).toBeVisible();
    await page.unroute("**/content?expected_checksum=*");
    await addEntry(page, { Title: "Added later" });
    await save(page);
    await page.reload();
    await unlock(page, name);
    await expect(page.getByRole("button", { name: /Slow line/ })).toBeVisible();
    await expect(page.getByRole("button", { name: /Added later/ })).toBeVisible();
  });

  for (const inFlight of [true, false]) {
    const scenario = inFlight ? "already in progress" : "started at sign-out";
    test(`sign-out bounds a stalled large save ${scenario}`, async ({ page }) => {
      await page.clock.install();
      await page.context().clearCookies();
      await page.goto("/login");
      await signIn(page);
      await createVault(page);
      await addEntry(page, {
        Title: "In progress",
        Notes: randomBytes(1_500_000).toString("base64"),
      });
      let requests = 0;
      await page.route("**/content?expected_checksum=*", () => { requests++; });
      if (inFlight) {
        await page.getByRole("button", { name: "Save", exact: true }).click();
        await expect.poll(() => requests).toBe(1);
      }
      await page.locator(".navbar .dropdown-end [tabindex]").first().click();
      await page.getByText("Sign out", { exact: true }).last().click();
      await expect(page.getByText("Vault locked. Saving changes…")).toBeVisible();
      await expect.poll(() => requests).toBe(1);
      await page.clock.fastForward(5100);
      await page.waitForURL(/\/login/, { timeout: 5000 });
      expect(requests).toBe(1);
      expect((await page.request.get("/api/files")).status()).toBe(401);

      // Stay in the same tab so the locked, unsaved vault can be recovered.
      await page.unroute("**/content?expected_checksum=*");
      await signIn(page);
      await page.locator('a[href="/passwords"]:visible').first().click();
      await expect(page.getByText(/Saving timed out during sign-out/)).toBeVisible();
      await page.getByPlaceholder("Master password", { exact: true }).fill(MASTER);
      await page.getByRole("button", { name: "Unlock", exact: true }).click();
      await expect(page.getByRole("button", { name: /In progress/ })).toBeVisible();
      await save(page);
    });
  }

  test("signing out saves the open vault", async ({ page }) => {
    // Its own session: signing out ends it, and the other tests share theirs.
    await page.context().clearCookies();
    await page.goto("/login");
    await signIn(page);
    const name = await createVault(page);
    await addEntry(page, { Title: "Written before signing out" });
    await page.locator(".navbar .dropdown-end [tabindex]").first().click();
    await page.getByText("Sign out", { exact: true }).last().click();
    await page.waitForURL(/\/login/, { timeout: 15000 });

    await signIn(page);
    await page.goto("/passwords");
    await unlock(page, name);
    await expect(
      page.getByRole("button", { name: /Written before signing out/ })
    ).toBeVisible({ timeout: 30000 });
  });

  test("the vault is usable on a phone", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 800 });
    await createVault(page);
    await addEntry(page, { Title: "Phone entry", Username: "me" });
    await page.getByRole("button", { name: "Back to the list" }).click();
    await expect(page.getByLabel("Group", { exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: /Phone entry/ })).toBeVisible();
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - window.innerWidth
    );
    expect(overflow).toBeLessThanOrEqual(0);
  });
});
