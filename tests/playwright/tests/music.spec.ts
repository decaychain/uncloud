import { test, expect } from "@playwright/test";
import type { APIRequestContext, Page } from "@playwright/test";
import { randomUUID } from "crypto";
import { createFolder, upload, wav } from "../helpers/files";

const unique = (name: string) => `${name}-${randomUUID().slice(0, 8)}`;

async function tracks(request: APIRequestContext, names: string[]) {
  const folder = await createFolder(request, unique("music"));
  await request.put(`/api/folders/${folder.id}`, { data: { music_include: "include" } });
  const files = [];
  for (const name of names) {
    files.push(
      await upload(request, name, wav(60), { mimeType: "audio/wav", parentId: folder.id }),
    );
  }
  return { folder, files };
}

async function playlist(request: APIRequestContext, files: { id: string }[]) {
  const name = unique("list");
  const created = await (await request.post("/api/playlists", { data: { name } })).json();
  const added = await request.post(`/api/playlists/${created.id}/tracks`, {
    data: { file_ids: files.map((f) => f.id) },
  });
  expect(added.ok()).toBeTruthy();
  return { id: created.id as string, name };
}

// The library shows files without tags under their name, less the extension.
const titles = (page: Page) =>
  page.locator("tbody tr").evaluateAll((rows) =>
    rows.map((row) => row.querySelector("td:nth-child(4)")!.textContent!.trim()),
  );

test.describe("Music", () => {
  test("a playlist that could not be changed shows the truth again", async ({
    page,
    request,
  }) => {
    const { files } = await tracks(request, ["a.wav", "b.wav", "c.wav"]);
    const list = await playlist(request, files);
    await page.goto(`/music/playlist/${list.id}`);
    await expect.poll(() => titles(page)).toEqual(["a", "b", "c"]);

    await page.route("**/playlists/*/tracks", (route) =>
      route.request().method() === "DELETE"
        ? route.fulfill({ status: 500, json: { error: "Database is offline" } })
        : route.continue(),
    );
    // A real outage can also prevent the reconciliation request.
    const detail = `**/api/playlists/${list.id}`;
    await page.route(detail, (route) => route.fulfill({ status: 503, body: "Offline" }));
    const refresh = page.waitForResponse((r) => r.url().endsWith("/api/playlists/" + list.id) && r.status() === 503);
    const row = page.getByRole("row", { name: /\bb\b/ });
    await row.hover();
    await row.getByTitle("Remove from playlist").click();
    await expect(page.getByText("Database is offline")).toBeVisible();
    await refresh;
    await expect.poll(() => titles(page)).toEqual(["a", "b", "c"]);

    await page.unroute(detail);
    await page.getByRole("button", { name: "Reload" }).click();
    await expect.poll(() => titles(page)).toEqual(["a", "b", "c"]);
    await page.unroute("**/playlists/*/tracks");
    await row.hover();
    const saved = page.waitForResponse((r) => r.request().method() === "DELETE");
    await row.getByTitle("Remove from playlist").click();
    await expect.poll(() => titles(page)).toEqual(["a", "c"]);
    expect((await saved).ok()).toBeTruthy();
    await page.reload();
    await expect.poll(() => titles(page)).toEqual(["a", "c"]);
  });

  test("a list that changes during a drag does not move another track", async ({ page, request }) => {
    const { files } = await tracks(request, ["a.wav", "b.wav", "c.wav", "d.wav"]);
    const list = await playlist(request, files);
    await page.goto(`/music/playlist/${list.id}`);
    await expect.poll(() => titles(page)).toEqual(["a", "b", "c", "d"]);
    let reorders = 0;
    page.on("request", (r) => {
      if (r.url().endsWith("/reorder")) reorders++;
    });
    const row = (n: number) => page.locator("tbody tr").nth(n);
    const drag = async (from: number, to: number, meanwhile = async () => {}) => {
      await row(from).locator("td").first().hover();
      await page.mouse.down();
      await row(to).hover();
      await meanwhile();
      await row(to).hover({ position: { x: 90, y: 8 } });
      await page.mouse.up();
    };
    await drag(2, 1, async () => {
      await request.delete(`/api/files/${files[0].id}`);
      await expect.poll(() => titles(page)).toEqual(["b", "c", "d"]);
    });
    await page.waitForTimeout(500);
    expect(reorders).toBe(0);
    expect(await titles(page)).toEqual(["b", "c", "d"]);

    await drag(2, 0);
    await expect.poll(() => titles(page)).toEqual(["d", "b", "c"]);
    expect(reorders).toBe(1);
  });

  test("shuffle plays every track once", async ({ page, request }) => {
    const names = ["1.wav", "2.wav", "3.wav", "4.wav"];
    const { files } = await tracks(request, names);
    const list = await playlist(request, files);
    await page.goto(`/music/playlist/${list.id}`);
    await page.getByRole("button", { name: "Play All" }).click();
    const player = page.locator(".fixed.bottom-0");
    await player.getByTitle("Shuffle: off").first().click();
    const played = [];
    for (const last of [false, false, false, true]) {
      played.push(await player.locator(".font-medium").first().textContent());
      const next = player.getByTitle("Next");
      if (last) await expect(next).toBeDisabled();
      else await next.click();
    }
    expect([...played].sort()).toEqual(["1", "2", "3", "4"]);
  });

  test("a track that cannot be played says so", async ({ page, request }) => {
    const folder = await createFolder(request, unique("broken"));
    const file = await upload(request, "broken.wav", "no sound in here", {
      mimeType: "audio/wav",
      parentId: folder.id,
    });
    const list = await playlist(request, [file]);
    await page.goto(`/music/playlist/${list.id}`);
    await page.getByRole("button", { name: "Play All" }).click();
    await expect(page.getByText("Cannot be played")).toBeVisible();
  });

  test("a new playlist from a track shows up in the library", async ({ page, request }) => {
    const { folder } = await tracks(request, ["song.wav"]);
    await page.goto(`/music/scope/folder/${folder.id}`);
    await page.getByPlaceholder("Search artists").fill("song");
    const row = page.locator("tbody tr", { hasText: "song" });
    await row.hover();
    // Slow, to type the name before the existing playlists are listed
    await page.route("**/api/playlists", async (route) => {
      if (route.request().method() === "GET") await new Promise((r) => setTimeout(r, 1000));
      await route.continue();
    });
    await row.getByTitle("Add to playlist").click();
    const name = unique("fresh");
    const dialog = page.locator(".modal-open");
    await dialog.getByRole("button", { name: "+ New playlist" }).click();
    await dialog.getByPlaceholder("New playlist name").fill(name);
    await dialog.getByPlaceholder("New playlist name").press("Enter");
    await expect(dialog).toContainText(`Added to "${name}"`);
    await dialog.getByRole("button", { name: "Close" }).click();
    await page.goto("/music");
    await expect(page.getByRole("link", { name: `${name} 1 track` })).toBeVisible();
  });
});
