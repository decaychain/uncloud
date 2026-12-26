import { test, expect } from "@playwright/test";
import { randomUUID } from "crypto";
import { FRIEND, openAsFriend } from "../helpers/friend";
import { createFolder, item, openMenu, upload } from "../helpers/files";

const unique = (name: string) => `${name}-${randomUUID().slice(0, 8)}`;

test.describe("Share links", () => {
  test("links can be created, used and deleted", async ({ page, request, browser }) => {
    const file = await upload(request, unique("shared") + ".txt", "for everybody");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Share link").click();
    const dialog = page.locator(".modal-open");
    await dialog.locator("select").last().selectOption("1");
    await dialog.getByRole("button", { name: "Create Link" }).click();
    const link = await dialog.locator("input[readonly]").inputValue();

    const visitor = await browser.newContext({ storageState: { cookies: [], origins: [] } });
    try {
      const guest = await visitor.newPage();
      await guest.goto(link);
      await expect(guest.getByText(file.name)).toBeVisible();
      const token = link.split("/").pop();
      const download = await visitor.request.get(`/api/public/${token}/download`);
      expect(await download.text()).toBe("for everybody");
    } finally {
      await visitor.close();
    }

    await page.goto("/shares");
    const card = page.locator(".card", { hasText: file.name });
    await expect(card).toContainText("Downloads: 1 / 1");
    await expect(card).toContainText("Used up");

    await page.route("**/shares/*", (route) =>
      route.request().method() === "DELETE"
        ? route.fulfill({ status: 500, json: { error: "Database is offline" } })
        : route.continue(),
    );
    await card.getByTitle("Delete share link").click();
    await page.locator(".modal-open").getByRole("button", { name: "Delete" }).click();
    await expect(page.getByText("Database is offline")).toBeVisible();
    await expect(card).toBeVisible();

    await page.unroute("**/shares/*");
    await card.getByTitle("Delete share link").click();
    await page.locator(".modal-open").getByRole("button", { name: "Delete" }).click();
    await expect(card).toBeHidden();
  });
});

test.describe("Shared folders", () => {
  test("changes appear for everybody, and leaving keeps the owner's files", async ({
    page,
    request,
    browser,
    baseURL,
  }) => {
    const folder = await createFolder(request, unique("team"));
    await upload(request, "plan.txt", "text", { parentId: folder.id });
    const friend = await openAsFriend(browser, request, baseURL!);
    try {
      const shared = await request.post("/api/folder-shares", {
        data: {
          folder_id: folder.id,
          grantee_username: FRIEND,
          permission: "read_write",
        },
      });
      expect(shared.ok()).toBeTruthy();

      const source = await upload(friend.request, unique("private") + ".txt", "draft");
      const copy = await friend.request.post(`/api/files/${source.id}/copy`, {
        data: { parent_id: folder.id, name: "public.txt" },
      });
      expect(copy.ok()).toBeTruthy();
      const copied = await copy.json();
      const { events } = await (await request.get("/api/sync-events")).json();
      const activity = events.find((e: { resource_id: string }) => e.resource_id === copied.id);
      expect(activity.path).toMatch(/\/public\.txt$/);
      expect(JSON.stringify(activity)).not.toContain(source.name);

      await friend.goto(`/folder/${folder.id}`);
      await expect(friend.getByText("plan.txt")).toBeVisible();
      await upload(request, "new from the owner.txt", "text", { parentId: folder.id });
      await expect(friend.getByText("new from the owner.txt")).toBeVisible();

      await friend.goto("/");
      const menu = await openMenu(friend, folder.id);
      await menu.getByText("Properties").click();
      await expect(friend.getByText("who decides who else has access")).toBeVisible();
      await friend.getByRole("tab", { name: "Gallery" }).click();
      const choice = friend.locator("select", { hasText: "show images in Gallery" });
      await choice.selectOption("include");
      const saved = friend.waitForResponse(
        (r) => r.request().method() === "PUT" && r.url().includes(folder.id),
      );
      await friend.getByRole("button", { name: /^Save/ }).click();
      expect((await saved).ok()).toBeTruthy();
      const own = await (await friend.request.get(`/api/folders/${folder.id}`)).json();
      expect(own.gallery_include).toBe("include");

      await friend.goto("/");
      await (await openMenu(friend, folder.id)).getByText("Leave share").click();
      const dialog = friend.locator(".modal-open");
      await expect(dialog).toContainText("The owner keeps everything");
      await dialog.getByRole("button", { name: "Leave" }).click();
      await expect(item(friend, folder.id)).toBeHidden();
    } finally {
      await friend.context().close();
    }
    await page.goto(`/folder/${folder.id}`);
    await expect(page.getByText("plan.txt")).toBeVisible();
  });

  test("each tab shows its own shares when switching between them", async ({
    page,
    request,
    browser,
    baseURL,
  }) => {
    const me = await (await request.get("/api/auth/me")).json();
    const friend = await openAsFriend(browser, request, baseURL!);
    try {
      const mine = await createFolder(request, unique("mine"));
      const theirs = await createFolder(friend.request, unique("theirs"));
      const share = async (owner: typeof request, id: string, grantee: string) => {
        const made = await owner.post("/api/folder-shares", {
          data: { folder_id: id, grantee_username: grantee, permission: "read_only" },
        });
        expect(made.ok()).toBeTruthy();
      };
      await share(request, mine.id, FRIEND);
      await share(friend.request, theirs.id, me.username);

      await page.goto("/shares");
      const own = page.locator(".card", { hasText: mine.name });
      const other = page.locator(".card", { hasText: theirs.name });
      for (let round = 0; round < 2; round++) {
        await page.getByRole("tab", { name: "Shared by me" }).click();
        await expect(own.getByTitle("Revoke share")).toBeAttached();
        await expect(other).toBeHidden();
        await page.getByRole("tab", { name: "Shared with me" }).click();
        await expect(other.getByTitle("Leave share")).toBeAttached();
        await expect(own).toBeHidden();
      }
    } finally {
      await friend.context().close();
    }
  });

  test("an outage does not make a folder look unshared", async ({ page, request, browser, baseURL }) => {
    const folder = await createFolder(request, unique("offline"));
    const friend = await openAsFriend(browser, request, baseURL!);
    await friend.context().close();
    const made = await request.post("/api/folder-shares", {
      data: { folder_id: folder.id, grantee_username: FRIEND, permission: "read_only" },
    });
    expect(made.ok()).toBeTruthy();
    await page.goto("/");
    await (await openMenu(page, folder.id)).getByText("Properties").click();
    const choice = page.locator("select.select-xs");
    await expect(choice).toHaveValue("read_only");
    await page.route("**/api/folder-shares/**", (route) =>
      route.fulfill({ status: 503, json: { error: "Offline" } }),
    );
    const reloaded = page.waitForResponse(
      (r) => r.request().method() === "GET" && r.url().includes("/folder-shares/folder/"),
    );
    await choice.selectOption("read_write");
    await (await reloaded).finished();
    await expect(page.getByText("Offline").first()).toBeVisible();
    await expect(page.getByText("This folder is not shared with anyone.")).toBeHidden();
  });
});
