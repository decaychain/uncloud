import { test, expect } from "@playwright/test";
import type { APIRequestContext, Page } from "@playwright/test";
import { randomUUID } from "crypto";
import { openAsFriend } from "../helpers/friend";
import { createFolder, item, openMenu, png, upload } from "../helpers/files";

const unique = (name: string) => `${name}-${randomUUID().slice(0, 8)}`;

async function dropFiles(page: Page, files: Record<string, string>) {
  const data = await page.evaluateHandle((entries) => {
    const transfer = new DataTransfer();
    for (const [name, text] of Object.entries(entries)) {
      transfer.items.add(new File([text], name, { type: "text/plain" }));
    }
    return transfer;
  }, files);
  await page.locator(".breadcrumbs").dispatchEvent("dragenter", { dataTransfer: data });
  const target = page.getByTestId("drop-target");
  await expect(target).toBeVisible();
  await target.dispatchEvent("drop", { dataTransfer: data });
}

test.describe("Item menu", () => {
  test("stays on screen wherever it is opened", async ({ page, request }) => {
    const folder = await createFolder(request, unique("menu"));
    const files = [];
    for (const n of [1, 2, 3, 4, 5, 6, 7, 8]) {
      files.push(await upload(request, `file ${n}.txt`, "text", { parentId: folder.id }));
    }
    const window = { width: 420, height: 520 };
    await page.setViewportSize(window);
    await page.goto(`/folder/${folder.id}`);

    for (const file of [files[0], files[5], files[7]]) {
      await item(page, file.id).scrollIntoViewIfNeeded();
      const menu = await openMenu(page, file.id);
      const box = (await menu.boundingBox())!;
      expect(box.x).toBeGreaterThanOrEqual(0);
      expect(box.y).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width).toBeLessThanOrEqual(window.width);
      expect(box.y + box.height).toBeLessThanOrEqual(window.height);
      await page.keyboard.press("Escape");
      await expect(menu).toBeHidden();
    }
  });

  test("stays open when the list changes", async ({ page, request }) => {
    const folder = await createFolder(request, unique("menu-live"));
    const parentId = folder.id;
    const file = await upload(request, "first.txt", "text", { parentId });
    await page.goto(`/folder/${folder.id}`);
    const menu = await openMenu(page, file.id);
    const added = await upload(request, "second.txt", "text", { parentId });
    await expect(item(page, added.id)).toBeVisible();
    await expect(menu).toBeVisible();
    await menu.getByText("Rename").click();
    await expect(page.locator(".modal-open input")).toHaveValue("first.txt");
  });

  test("closing it does not open the folder", async ({ page, request }) => {
    const folder = await createFolder(request, unique("menu-folder"));
    await page.goto("/");
    await page.locator("button[title='Grid view']").click();
    const menu = await openMenu(page, folder.id);
    await page.mouse.click(5, 5);
    await expect(menu).toBeHidden();
    await expect(page).toHaveURL(/\/$/);
  });
});

test.describe("Uploads", () => {
  test("files can be dropped on a folder that is not empty", async ({ page, request }) => {
    const folder = await createFolder(request, unique("drop"));
    await upload(request, "there.txt", "text", { parentId: folder.id });
    await page.goto(`/folder/${folder.id}`);
    await expect(page.getByText("there.txt")).toBeVisible();
    await dropFiles(page, { "dropped 1.txt": "a", "dropped 2.txt": "b" });
    await expect(page.getByTestId("uploads")).toContainText("2 files uploaded");
    await expect(page.getByTestId("uploads")).toBeHidden({ timeout: 10_000 });
    await expect(page.getByText("dropped 1.txt")).toBeVisible();
    await expect(page.getByText("dropped 2.txt")).toBeVisible();
  });

  test("an image of the page is not taken for a new file", async ({ page, request }) => {
    const folder = await createFolder(request, unique("drag"));
    const image = await upload(request, "photo.png", png(1, 2, 3), {
      mimeType: "image/png",
      parentId: folder.id,
    });
    await page.goto(`/folder/${folder.id}`);
    await page.locator("button[title='Grid view']").click();
    await expect(item(page, image.id).locator("img")).toHaveAttribute("draggable", "false");
    const data = await page.evaluateHandle(() => {
      const transfer = new DataTransfer();
      transfer.items.add(new File(["x"], "photo.png", { type: "image/png" }));
      transfer.setData("text/html", "<img>");
      return transfer;
    });
    await page.locator(".breadcrumbs").dispatchEvent("dragenter", { dataTransfer: data });
    await page.waitForTimeout(300);
    await expect(page.getByTestId("drop-target")).toBeHidden();
  });

  test("a refused file does not stop the others and can be retried", async ({
    page,
    request,
  }) => {
    const folder = await createFolder(request, unique("upload"));
    const taken = await upload(request, "taken.txt", "old", { parentId: folder.id });
    await page.goto(`/folder/${folder.id}`);
    await page.setInputFiles("#uc-file-upload", [
      { name: "taken.txt", mimeType: "text/plain", buffer: Buffer.from("new") },
      { name: "fine.txt", mimeType: "text/plain", buffer: Buffer.from("new") },
    ]);
    const panel = page.getByTestId("uploads");
    await expect(panel).toContainText("1 of 2 not uploaded");
    await expect(panel).toContainText("taken.txt");
    await expect(item(page, taken.id)).toBeVisible();
    await expect(page.getByText("fine.txt")).toBeVisible();

    await request.delete(`/api/files/${taken.id}`);
    await panel.getByRole("button", { name: "Retry" }).click();
    await expect(panel).toContainText("uploaded");
    await expect(page.getByText("taken.txt")).toBeVisible();
  });

  test("uploads go on while another page is open", async ({ page, request }) => {
    const folder = await createFolder(request, unique("background"));
    await page.goto(`/folder/${folder.id}`);
    let release = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    await page.route("**/uploads/simple", async (route) => {
      await held;
      await route.continue();
    });
    await page.setInputFiles("#uc-file-upload", [
      { name: "one.txt", mimeType: "text/plain", buffer: Buffer.from("1") },
      { name: "two.txt", mimeType: "text/plain", buffer: Buffer.from("2") },
    ]);
    const panel = page.getByTestId("uploads");
    await expect(panel).toContainText("Uploading 1 of 2");
    await page.locator("a[href='/trash']").first().click();
    await expect(page).toHaveURL(/trash/);
    await expect(panel).toContainText("Uploading 1 of 2");
    release();
    await expect(panel).toContainText("2 files uploaded");
    const stored = await (await request.get(`/api/files?parent_id=${folder.id}`)).json();
    expect(stored.map((f: any) => f.name).sort()).toEqual(["one.txt", "two.txt"]);
  });
});

test.describe("Text files", () => {
  const editor = (page: Page) => page.locator("textarea");

  test("editing asks before dropping changes and saves what was typed", async ({
    page,
    request,
  }) => {
    const file = await upload(request, unique("notes") + ".txt", "first\r\nsecond\r\n");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
    await expect(editor(page)).toHaveValue("first\nsecond\n");
    await editor(page).fill("first\nchanged\n");

    await page.getByRole("button", { name: "Close", exact: true }).click();
    const question = page.locator(".modal-open", { hasText: "Discard your changes?" });
    await question.getByRole("button", { name: "Cancel" }).click();
    await expect(editor(page)).toHaveValue("first\nchanged\n");

    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Saved", { exact: true })).toBeVisible();
    const stored = await request.get(`/api/files/${file.id}/download`);
    expect(await stored.text()).toBe("first\r\nchanged\r\n");

    await editor(page).fill("");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Saved", { exact: true })).toBeVisible();
    expect(await (await request.get(`/api/files/${file.id}/download`)).text()).toBe("");
    await page.getByRole("button", { name: "Close", exact: true }).click();
    await expect(editor(page)).toBeHidden();
  });

  test("somebody else's newer version is not overwritten silently", async ({
    page,
    request,
  }) => {
    const file = await upload(request, unique("conflict") + ".txt", "original");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
    await editor(page).fill("mine");
    await request.post(`/api/files/${file.id}/content`, {
      multipart: {
        file: { name: file.name, mimeType: "text/plain", buffer: Buffer.from("theirs") },
      },
    });
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Somebody changed this file")).toBeVisible();
    expect(await (await request.get(`/api/files/${file.id}/download`)).text()).toBe("theirs");

    await page.getByRole("button", { name: "Replace theirs" }).click();
    await expect(page.getByText("Saved", { exact: true })).toBeVisible();
    expect(await (await request.get(`/api/files/${file.id}/download`)).text()).toBe("mine");
  });

  test("a file that did not load cannot be saved", async ({ page, request }) => {
    const file = await upload(request, unique("broken") + ".txt", "precious");
    await page.goto("/");
    await page.route(`**/files/${file.id}/download`, (route) =>
      route.fulfill({ status: 503, body: "Busy" }),
    );
    await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
    await expect(page.getByText("Busy")).toBeVisible();
    await expect(page.getByRole("button", { name: "Save" })).toBeHidden();
    await page.unroute(`**/files/${file.id}/download`);
    await page.getByRole("button", { name: "Retry" }).click();
    await expect(editor(page)).toHaveValue("precious");
  });

  const notice = (page: Page) => page.getByTestId("unsaved-text");
  const stored = async (request: APIRequestContext, id: string) =>
    (await request.get(`/api/files/${id}/download`)).text();

  test("the Back button does not lose unsaved text", async ({ page, request }) => {
    const folder = await createFolder(request, unique("back"));
    const file = await upload(request, "notes.txt", "original", { parentId: folder.id });
    for (const start of ["/", "/trash"]) {
      await page.goto(start);
      await page.evaluate((path) => {
        history.pushState(null, "", path);
        dispatchEvent(new PopStateEvent("popstate"));
      }, `/folder/${folder.id}`);
      await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
      await editor(page).fill(`typed after ${start}`);
      await expect(notice(page)).toBeHidden();
      await page.goBack();
      await expect(editor(page)).toBeHidden();
      await expect(notice(page)).toContainText("notes.txt");

      await notice(page).getByRole("button", { name: "Continue editing" }).click();
      await expect(editor(page)).toHaveValue(`typed after ${start}`);
      await page.getByRole("button", { name: "Save" }).click();
      await expect(page.getByText("Saved", { exact: true })).toBeVisible();
      await page.getByRole("button", { name: "Close", exact: true }).click();
      await expect(editor(page)).toBeHidden();
      await expect(notice(page)).toBeHidden();
      expect(await stored(request, file.id)).toBe(`typed after ${start}`);
    }
  });

  test("unsaved text survives a new sign-in", async ({ page, request, context }) => {
    const file = await upload(request, unique("expired") + ".txt", "original");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
    await editor(page).fill("typed");
    await context.clearCookies();
    await page.getByRole("button", { name: "Save" }).click();
    await page.getByRole("button", { name: "Log in" }).click();
    await page.getByPlaceholder("Enter your username").fill("e2euser");
    await page.getByPlaceholder("Enter your password").fill("TestPassword123!");
    await page.getByRole("button", { name: "Sign in" }).click();
    await notice(page).getByRole("button", { name: "Continue editing" }).click();
    await expect(editor(page)).toHaveValue("typed");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Saved", { exact: true })).toBeVisible();
    expect(await stored(request, file.id)).toBe("typed");
  });

  test("a reload asks first and keeps the text next to a newer version", async ({
    page,
    request,
  }) => {
    const file = await upload(request, unique("reload") + ".txt", "original");
    const questions: string[] = [];
    page.on("dialog", async (dialog) => {
      questions.push(dialog.type());
      await dialog.accept();
    });
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
    await editor(page).fill("mine");
    await request.post(`/api/files/${file.id}/content`, {
      multipart: {
        file: { name: file.name, mimeType: "text/plain", buffer: Buffer.from("theirs") },
      },
    });
    await page.reload();
    expect(questions).toEqual(["beforeunload"]);
    await notice(page).getByRole("button", { name: "Continue editing" }).click();
    await expect(editor(page)).toHaveValue("mine");
    await expect(page.getByText("Somebody changed this file")).toBeVisible();
    await page.getByRole("button", { name: "Discard mine" }).click();
    await expect(editor(page)).toHaveValue("theirs");
    await page.getByRole("button", { name: "Close", exact: true }).click();
    await expect(notice(page)).toBeHidden();
    await page.waitForTimeout(600);
    await page.reload();
    await expect(item(page, file.id)).toBeVisible();
    await expect(notice(page)).toBeHidden();
    expect(questions).toHaveLength(1);
  });

  async function leaveDraft(page: Page, id: string, text: string) {
    await page.goto("/");
    await (await openMenu(page, id)).getByText("Edit", { exact: true }).click();
    await editor(page).fill(text);
    await page.evaluate(() => {
      history.pushState(null, "", "/trash");
      dispatchEvent(new PopStateEvent("popstate"));
    });
    await expect(notice(page)).toBeVisible();
  }

  test("a draft over a binary replacement can only be copied", async ({ page, request }) => {
    const file = await upload(request, unique("binary") + ".txt", "original");
    await leaveDraft(page, file.id, "mine");
    const replacement = await request.post(`/api/files/${file.id}/content`, {
      multipart: {
        file: { name: file.name, mimeType: "text/plain", buffer: Buffer.from([0xff]) },
      },
    });
    expect(replacement.ok()).toBeTruthy();
    await notice(page).getByRole("button", { name: "Continue editing" }).click();
    await expect(editor(page)).toHaveValue("mine");
    await expect(editor(page)).not.toBeEditable();
    await expect(page.getByRole("button", { name: /Save|Replace theirs/ })).toHaveCount(0);
  });

  test("viewing a file that already holds the draft removes the notice", async ({
    page,
    request,
  }) => {
    const file = await upload(request, unique("same") + ".txt", "original");
    await leaveDraft(page, file.id, "mine");
    const saved = await request.post(`/api/files/${file.id}/content`, {
      multipart: {
        file: { name: file.name, mimeType: "text/plain", buffer: Buffer.from("mine") },
      },
    });
    expect(saved.ok()).toBeTruthy();
    await page.evaluate(() => {
      history.pushState(null, "", "/");
      dispatchEvent(new PopStateEvent("popstate"));
    });
    await item(page, file.id).dblclick();
    await expect(page.locator("pre", { hasText: "mine" })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.locator("pre", { hasText: "mine" })).toBeHidden();
    await expect(notice(page)).toBeHidden();
  });

  test("an empty draft survives a failed load and retry", async ({ page, request }) => {
    const file = await upload(request, unique("empty") + ".txt", "original");
    await leaveDraft(page, file.id, "");
    await page.route(`**/files/${file.id}/download*`, route => route.abort(), { times: 1 });
    await notice(page).getByRole("button", { name: "Continue editing" }).click();
    await expect(page.locator(".alert-error")).toBeVisible();
    await page.getByRole("button", { name: "Retry" }).click();
    await expect(editor(page)).toBeEditable();
    await expect(editor(page)).toHaveValue("");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Saved", { exact: true })).toBeVisible();
    expect(await stored(request, file.id)).toBe("");
  });

  test("a storage failure warns and retries without another edit", async ({ page, request }) => {
    const file = await upload(request, unique("quota") + ".txt", "original");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
    await page.evaluate(() => {
      const set = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key, value) {
        if (key === "uncloud_text_drafts") {
          Storage.prototype.setItem = set;
          throw new DOMException("Full", "QuotaExceededError");
        }
        set.call(this, key, value);
      };
    });
    await editor(page).fill("preserved");
    const warning = page.getByText("Draft storage failed");
    await expect(warning).toBeVisible();
    await expect(warning).toBeHidden({ timeout: 10000 });
    expect(await page.evaluate(() => sessionStorage.getItem("uncloud_text_drafts"))).toContain("preserved");
  });

  test("text of a deleted file can still be read and then dropped", async ({ page, request }) => {
    const file = await upload(request, unique("gone") + ".txt", "original");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
    await editor(page).fill("precious");
    await page.evaluate(() => {
      history.pushState(null, "", "/trash");
      dispatchEvent(new PopStateEvent("popstate"));
    });
    await request.delete(`/api/files/${file.id}`);
    await notice(page).getByRole("button", { name: "Continue editing" }).click();
    await expect(editor(page)).toHaveValue("precious");
    await expect(page.locator(".alert-error")).toBeVisible();
    await page.getByRole("button", { name: "Close", exact: true }).click();
    const question = page.locator(".modal-open", { hasText: "Discard your changes?" });
    await question.getByRole("button", { name: "Discard" }).click();
    await expect(editor(page)).toBeHidden();
    await expect(notice(page)).toBeHidden();
  });

  test("long and binary files can only be viewed", async ({ page, request }) => {
    const long = await upload(request, unique("long") + ".txt", "x".repeat(1_200_000));
    const latin = await upload(
      request,
      unique("latin") + ".txt",
      Buffer.from([0x63, 0x61, 0x66, 0xe9]),
    );
    await page.goto("/");
    for (const [file, reason] of [
      [long, "Only the first megabyte"],
      [latin, "not UTF-8"],
    ] as const) {
      await (await openMenu(page, file.id)).getByText("Edit", { exact: true }).click();
      await expect(page.getByText(reason)).toBeVisible();
      await expect(editor(page)).toBeHidden();
      await expect(page.getByRole("button", { name: "Edit" })).toBeHidden();
      await page.keyboard.press("Escape");
      await expect(page.getByText(reason)).toBeHidden();
    }
  });

  test("scripts in Markdown do not run", async ({ page, request }) => {
    const file = await upload(
      request,
      unique("evil") + ".md",
      "# Title\n\n<img src=x onerror=\"window.hacked = true\">\n\n[link](javascript:alert(1))\n",
      { mimeType: "text/markdown" },
    );
    await page.goto("/");
    await item(page, file.id).dblclick();
    const text = page.locator(".prose");
    await expect(text.locator("h1")).toHaveText("Title");
    await expect(text.locator("img")).toHaveCount(0);
    await expect(text.locator("a")).toHaveAttribute("href", "");
    expect(await page.evaluate(() => (window as any).hacked)).toBeUndefined();
  });
});

test.describe("Dialogs", () => {
  test("a failed deletion is reported", async ({ page, request }) => {
    const file = await upload(request, unique("keep") + ".txt", "text");
    await page.goto("/");
    await page.route(`**/files/${file.id}`, (route) =>
      route.request().method() === "DELETE"
        ? route.fulfill({ status: 500, json: { error: "Storage is offline" } })
        : route.continue(),
    );
    await (await openMenu(page, file.id)).getByText("Delete").click();
    const dialog = page.locator(".modal-open");
    await expect(dialog).toContainText("It moves to the trash.");
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(dialog).toContainText("Storage is offline");
    await page.unroute(`**/files/${file.id}`);
    await dialog.getByRole("button", { name: "Try again" }).click();
    await expect(dialog).toBeHidden();
    await expect(item(page, file.id)).toBeHidden();
  });

  test("a failed destination must load before a move", async ({ page, request }) => {
    const target = await createFolder(request, unique("target"));
    const file = await upload(request, unique("move") + ".txt", "here");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Move to").click();
    const dialog = page.locator(".modal-open");
    await page.route(`**/api/folders?parent_id=${target.id}`, (route) =>
      route.fulfill({ status: 503, json: { error: "Offline" } }), { times: 1 });
    await dialog.getByText(target.name).click();
    await expect(dialog).toContainText("Offline");
    const move = dialog.getByRole("button", { name: "Move Here" });
    await expect(move).toBeDisabled();
    await dialog.getByRole("button", { name: "Retry" }).click();
    await expect(dialog.locator(".breadcrumbs")).toContainText(target.name);
    await move.click();
    await expect(dialog).toBeHidden();
    expect((await (await request.get(`/api/files/${file.id}`)).json()).parent_id).toBe(target.id);
  });

  test("a move goes on to its destination after a conflict", async ({ page, request }) => {
    const target = await createFolder(request, unique("target"));
    const name = unique("same") + ".txt";
    await upload(request, name, "there", { parentId: target.id });
    const file = await upload(request, name, "here");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Move to").click();
    const dialog = page.locator(".modal-open");
    await dialog.getByText(target.name).click();
    let release = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    const address = `**/files/${file.id}`;
    await page.route(address, async (route) => {
      if (route.request().method() === "PUT") await held;
      await route.continue();
    });
    const asked = page.waitForRequest(address);
    await dialog.getByRole("button", { name: "Move Here" }).click();
    await asked;
    await dialog.locator(".breadcrumbs").getByText("Files").click();
    await page.waitForTimeout(300);
    release();
    await dialog.getByRole("button", { name: "Retry" }).click();
    await expect(dialog).toBeHidden();
    const moved = await (await request.get(`/api/files/${file.id}`)).json();
    expect(moved.parent_id).toBe(target.id);
  });

  test("moving onto a taken name suggests a free one", async ({ page, request }) => {
    const target = await createFolder(request, unique("target"));
    const name = unique("same") + ".txt";
    await upload(request, name, "there", { parentId: target.id });
    const file = await upload(request, name, "here");
    await page.goto("/");
    await (await openMenu(page, file.id)).getByText("Move to").click();
    const dialog = page.locator(".modal-open");
    await dialog.getByText(target.name).click();
    await dialog.getByRole("button", { name: "Move Here" }).click();
    const input = dialog.locator("input");
    await expect(input).toHaveValue(name.replace(".txt", " (1).txt"));
    await input.press("Enter");
    await expect(dialog).toBeHidden();
    const moved = await (await request.get(`/api/files/${file.id}`)).json();
    expect(moved.name).toBe(name.replace(".txt", " (1).txt"));
  });

  test("a folder that fails to load can be retried", async ({ page, request }) => {
    const folder = await createFolder(request, unique("flaky"));
    await upload(request, "inside.txt", "text", { parentId: folder.id });
    await page.route("**/files?parent_id=*", (route) =>
      route.fulfill({ status: 502, body: "<html>Bad gateway</html>" }),
    );
    await page.goto(`/folder/${folder.id}`);
    await expect(page.getByText("Error loading files")).toBeVisible();
    await page.unroute("**/files?parent_id=*");
    await page.getByRole("button", { name: "Retry" }).click();
    await expect(page.getByText("inside.txt")).toBeVisible();
  });

  test("the trash follows changes made elsewhere", async ({ page, request }) => {
    const file = await upload(request, unique("gone") + ".txt", "text");
    await page.goto("/trash");
    await expect(page.getByRole("heading", { name: "Trash", exact: true })).toBeVisible();
    await expect(page.getByText(file.name)).toBeHidden();
    await request.delete(`/api/files/${file.id}`);
    await expect(page.getByText(file.name)).toBeVisible();
    await request.delete(`/api/trash/${file.id}`);
    await expect(page.getByText(file.name)).toBeHidden();
  });
});

test.describe("Images", () => {
  test("the viewer steps through the images and closes with Escape", async ({
    page,
    request,
  }) => {
    const folder = await createFolder(request, unique("images"));
    const parentId = folder.id;
    const mimeType = "image/png";
    // Fix the response order for the navigation assertions. File listings
    // have no guaranteed database order.
    await page.route(`**/api/files?parent_id=${parentId}`, async (route) => {
      const response = await route.fetch();
      const files = await response.json();
      files.sort((a: { name: string }, b: { name: string }) => a.name.localeCompare(b.name));
      await route.fulfill({ response, json: files });
    });
    await upload(request, "c.png", "not an image", { mimeType, parentId });
    await upload(request, "b.png", png(0, 200, 0), { mimeType, parentId });
    const first = await upload(request, "a.png", png(200, 0, 0), { mimeType, parentId });
    await page.goto(`/folder/${folder.id}`);
    await item(page, first.id).dblclick();
    await expect(page.getByText("1 / 3")).toBeVisible();
    await page.keyboard.press("ArrowRight");
    await expect(page.getByText("2 / 3")).toBeVisible();
    await page.keyboard.press("ArrowRight");
    await expect(page.getByText("This image cannot be shown here")).toBeVisible();
    await page.keyboard.press("ArrowRight");
    await expect(page.getByText("3 / 3")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByText("3 / 3")).toBeHidden();
  });
});

test.describe("Duplicates", () => {
  test("opposing cleanup requests leave one copy", async ({ request }) => {
    const content = unique("race");
    const a = await upload(request, content + "-a.txt", content);
    const b = await upload(request, content + "-b.txt", content);
    const { checksum_sha256: checksum } = await (await request.get(`/api/files/${a.id}`)).json();
    const remove = (id: string, keep_id: string) =>
      request.delete(`/api/files/${id}/duplicate`, { data: { checksum, keep_id } });
    const results = await Promise.all([remove(a.id, b.id), remove(b.id, a.id)]);
    expect(results.map((r) => r.status()).sort()).toEqual([204, 409]);
    const remaining = results[0].ok() ? b : a;
    expect(await (await request.get(`/api/files/${remaining.id}/download`)).text()).toBe(content);
  });

  for (const edited of ["kept", "extra"]) {
    test(`an edit to the ${edited} copy invalidates the scan`, async ({ page, request }) => {
      const name = unique("stale");
      const kept = await createFolder(request, name);
      const extra = await createFolder(request, name + " backup");
      const a = await upload(request, "a.txt", name, { parentId: kept.id });
      const b = await upload(request, "b.txt", name, { parentId: extra.id });
      await page.goto("/duplicates");
      const card = page.locator(".card", { hasText: name });
      await card.locator("select").selectOption({ label: name });
      const file = edited === "kept" ? a : b;
      const saved = await request.post(`/api/files/${file.id}/content`, {
        multipart: {
          file: { name: file.name, mimeType: "text/plain", buffer: Buffer.from(name + " changed") },
        },
      });
      expect(saved.ok()).toBeTruthy();
      await card.getByRole("button", { name: "Delete the other copies" }).click();
      await page.locator(".modal-open").getByRole("button", { name: "Delete" }).click();
      await expect(page.getByText(/changed since the scan/)).toBeVisible();
      for (const copy of [a, b]) {
        expect((await request.get(`/api/files/${copy.id}`)).ok()).toBeTruthy();
      }
    });
  }

  test("only the copies are deleted, not the rest of the folder", async ({
    browser,
    request: admin,
    baseURL,
  }) => {
    const page = await openAsFriend(browser, admin, baseURL!);
    try {
      const request = page.request;
      const name = unique("Project");
      const kept = await createFolder(request, name);
      const other = await createFolder(request, `${name} backup`);
      await upload(request, "LICENSE", name, { parentId: kept.id });
      await upload(request, "LICENSE", name, { parentId: other.id });
      await upload(request, "only here.txt", `only in ${name}`, { parentId: other.id });
      await page.goto("/duplicates");
      const card = page.locator(".card", { hasText: name });
      await card.locator("select").selectOption({ label: name });
      await card.getByRole("button", { name: "Delete the other copies" }).click();
      const dialog = page.locator(".modal-open");
      await expect(dialog).toContainText("1 file moves to the trash");
      await dialog.getByRole("button", { name: "Delete" }).click();
      await expect(card).toBeHidden();
      const left = await (await request.get(`/api/files?parent_id=${other.id}`)).json();
      expect(left.map((f: any) => f.name)).toEqual(["only here.txt"]);
    } finally {
      await page.context().close();
    }
  });
});
