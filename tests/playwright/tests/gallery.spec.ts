import { test, expect } from "@playwright/test";
import { randomUUID } from "crypto";
import type { APIRequestContext, Page } from "@playwright/test";
import { createFolder, png, upload } from "../helpers/files";

type Answer = "send" | "fail";

/** An album of `total` made-up images whose answers a test can hold back. */
async function openLongAlbum(page: Page, request: APIRequestContext, total: number, legacy = false) {
  const folder = await createFolder(request, `long-${randomUUID().slice(0, 8)}`);
  await request.put(`/api/folders/${folder.id}`, { data: { gallery_include: "include" } });
  const options = { mimeType: "image/png", parentId: folder.id };
  const real = await upload(request, "real.png", png(9, 9, 9), options);
  // Its processing would otherwise reload the album at any moment.
  await expect
    .poll(async () => (await request.get(`/api/files/${real.id}/thumb`)).status())
    .toBe(200);
  const names = Array.from({ length: total }, (_, i) => `image-${i}.png`);
  const files: (typeof real & { captured_at?: string })[] = names.map((name, i) => ({
    ...real,
    name,
    id: (total - i).toString(16).padStart(24, "0"),
  }));

  const frozen = new Set<string>();
  const held = new Map<string, Promise<Answer>>();
  const asked: string[] = [];
  if (legacy) {
    await page.route(/\/api\/files\/[a-f0-9]{24}$/, (route) => {
      asked.push("metadata");
      const file = files.find((f) => route.request().url().endsWith("/" + f.id));
      return file ? route.fulfill({ json: file }) : route.fulfill({ status: 404 });
    });
  }
  await page.route(/\/gallery\?/, async (route) => {
    const query = new URL(route.request().url()).searchParams;
    const fileId = query.get("file_id");
    if (fileId) {
      asked.push("lookup");
      await route.fulfill({
        json: legacy
          ? { files: files.slice(0, 1), next_cursor: "1" }
          : { files: files.filter((f) => f.id === fileId), next_cursor: null },
      });
      return;
    }
    const cursor = query.get("cursor");
    const kind = cursor ?? (query.has("limit") ? "reload" : "first");
    asked.push(kind);
    const answer = held.get(kind);
    // Optionally delay delivery of an already computed response.
    const snapshot = frozen.delete(kind) ? files.slice() : files;
    held.delete(kind);
    if ((await answer) === "fail") {
      await route.fulfill({ status: 503, body: "Too busy" });
      return;
    }
    const start = Number(cursor ?? 0);
    const end = start + Number(query.get("limit") ?? 60);
    await route.fulfill({
      json: {
        files: snapshot.slice(start, end),
        next_cursor: end < snapshot.length ? String(end) : null,
      },
    });
  });
  await page.goto(`/gallery/album/${folder.id}`);
  const images = page.locator("div[title^='image-']");
  await expect(images).toHaveCount(60);

  return {
    names,
    prepend() {
      const name = "image-new.png";
      names.unshift(name);
      files.unshift({ ...real, name, id: "f".repeat(24) });
    },
    /** Give an image another date, which puts it elsewhere in the list. */
    move(from: number, to: number, capturedAt?: string) {
      names.splice(to, 0, ...names.splice(from, 1));
      files.splice(to, 0, ...files.splice(from, 1));
      if (capturedAt) files[to] = { ...files[to], captured_at: capturedAt };
    },
    remove(index: number) {
      names.splice(index, 1);
      files.splice(index, 1);
    },
    images,
    asked: (kind: string) => asked.filter((k) => k === kind).length,
    /** Hold back the next answer of this kind until the returned call. */
    hold(kind: string, freeze = false) {
      if (freeze) frozen.add(kind);
      let release!: (answer: Answer) => void;
      held.set(kind, new Promise((resolve) => (release = resolve)));
      return release;
    },
    change: () => upload(request, `${randomUUID()}.png`, png(1, 1, 1), options),
    titles: () => images.evaluateAll((all) => all.map((e) => e.getAttribute("title"))),
  };
}

test.describe("Gallery", () => {
  test("new images appear without closing the open one", async ({ page, request }) => {
    const folder = await createFolder(request, `gallery-${randomUUID().slice(0, 8)}`);
    const included = await request.put(`/api/folders/${folder.id}`, {
      data: { gallery_include: "include" },
    });
    expect(included.ok()).toBeTruthy();
    const options = { mimeType: "image/png", parentId: folder.id };
    await upload(request, "first.png", png(200, 0, 0), options);

    await page.goto(`/gallery/album/${folder.id}`);
    await page.getByTitle("first.png").click();
    await expect(page.getByText("1 / 1")).toBeVisible();

    await upload(request, "second.png", png(0, 200, 0), options);
    await expect(page.getByText("2 / 2")).toBeVisible();
    await expect(page.locator("p", { hasText: "first.png" })).toBeVisible();
    await page.keyboard.press("ArrowLeft");
    await expect(page.locator("p", { hasText: "second.png" })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByTitle("second.png")).toBeVisible();
  });

  test("emptying an album closes the viewer for later uploads", async ({ page, request }) => {
    const folder = await createFolder(request, randomUUID());
    await request.put(`/api/folders/${folder.id}`, { data: { gallery_include: "include" } });
    const options = { mimeType: "image/png", parentId: folder.id };
    const first = await upload(request, "first.png", png(3, 4, 5), options);
    await page.goto(`/gallery/album/${folder.id}`);
    await page.getByTitle("first.png").click();
    await expect(page.getByText("1 / 1")).toBeVisible();
    await request.delete(`/api/files/${first.id}`);
    await expect(page.getByText("No images in this album")).toBeVisible();
    await upload(request, "second.png", png(1, 3, 7), options);
    await expect(page.getByTitle("second.png")).toBeVisible();
    await expect(page.getByText("1 / 1")).toBeHidden();
  });

  test("older images load while scrolling, also after an error", async ({ page, request }) => {
    test.setTimeout(60_000);
    const folder = await createFolder(request, `many-${randomUUID().slice(0, 8)}`);
    await request.put(`/api/folders/${folder.id}`, { data: { gallery_include: "include" } });
    // Reloads after live updates would remove the error.
    await page.route(/\/events(\?|$)/, (route) => route.fulfill({ status: 204 }));
    const total = 120;
    for (let start = 0; start < total; start += 10) {
      await Promise.all(
        Array.from({ length: 10 }, (_, i) =>
          upload(request, `${start + i}.png`, png(start + i, 0, 0), {
            mimeType: "image/png",
            parentId: folder.id,
          }),
        ),
      );
    }
    let failures = 1;
    await page.route("**/gallery?cursor=*", (route) =>
      failures-- > 0
        ? route.fulfill({ status: 503, body: "Too busy" })
        : route.continue(),
    );
    await page.goto(`/gallery/album/${folder.id}`);
    const images = page.locator("div[title$='.png']");
    await expect(images.first()).toBeVisible();
    await images.last().scrollIntoViewIfNeeded();
    await expect(page.getByText("Too busy")).toBeVisible();
    await page.getByRole("button", { name: "Retry" }).click();
    await expect(images).toHaveCount(total);
    const titles = await images.evaluateAll((all) => all.map((e) => e.getAttribute("title")));
    expect(new Set(titles).size).toBe(total);
  });

  for (const answer of ["send", "fail"] as const) {
    const outcome = answer === "send" ? "works" : "fails";
    test(`scrolling goes on when a live reload in between ${outcome}`, async ({
      page,
      request,
    }) => {
      const album = await openLongAlbum(page, request, 260);
      // A reload asks for 200 at a time, so the next one ends at the same place.
      await album.change();
      await expect(album.images).toHaveCount(200);

      const releasePage = album.hold("200");
      await album.images.last().scrollIntoViewIfNeeded();
      await expect.poll(() => album.asked("200")).toBeGreaterThanOrEqual(1);
      const releaseReload = album.hold("reload");
      const reloads = album.asked("reload");
      await album.change();
      await expect.poll(() => album.asked("reload")).toBeGreaterThan(reloads);
      releaseReload(answer);
      releasePage("send");

      await expect.poll(album.titles).toEqual(album.names);
    });
  }

  test("a page that arrives after a live reload is not added twice", async ({
    page,
    request,
  }) => {
    const album = await openLongAlbum(page, request, 260);
    const releaseReload = album.hold("reload");
    const releasePage = album.hold("60");
    await album.change();
    await expect.poll(() => album.asked("reload")).toBeGreaterThanOrEqual(1);
    await album.images.last().scrollIntoViewIfNeeded();
    await expect.poll(() => album.asked("60")).toBeGreaterThanOrEqual(1);
    releaseReload("send");
    await expect.poll(() => album.images.count()).toBeGreaterThanOrEqual(200);
    releasePage("send");

    await album.images.last().scrollIntoViewIfNeeded();
    await expect.poll(album.titles).toEqual(album.names);
  });

  test("a reload catches up with the page opened while it was loading", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 260);
    await album.change();
    await expect(album.images).toHaveCount(200);

    const release = album.hold("reload");
    const count = album.asked("reload");
    await album.change();
    await expect.poll(() => album.asked("reload")).toBeGreaterThan(count);
    await album.images.last().scrollIntoViewIfNeeded();
    await expect(album.images).toHaveCount(260);
    await album.images.last().click();
    await page.keyboard.press("ArrowLeft");
    await expect(page.getByText("259 / 260")).toBeVisible();

    album.prepend();
    release("send");
    // The replacement must fetch the tail too, before it can replace the grid.
    await expect.poll(() => album.asked("200")).toBeGreaterThanOrEqual(2);
    await expect.poll(album.titles).toEqual(album.names);
    await expect(page.getByText("260 / 261")).toBeVisible();
    await expect(page.locator("p", { hasText: "image-258.png" })).toBeVisible();
  });

  test("scrolling completes during a stalled reload and queued changes recover", async ({
    page, request,
  }) => {
    await page.clock.install();
    const album = await openLongAlbum(page, request, 260);
    await album.change();
    await expect(album.images).toHaveCount(200);
    const releasePage = album.hold("200");
    await album.images.last().scrollIntoViewIfNeeded();
    await expect.poll(() => album.asked("200")).toBeGreaterThanOrEqual(1);

    const release = album.hold("reload");
    const count = album.asked("reload");
    await album.change();
    await expect.poll(() => album.asked("reload")).toBeGreaterThanOrEqual(count + 1);
    releasePage("send");
    await expect.poll(album.titles).toEqual(album.names);
    await album.change();
    await page.waitForTimeout(1500);
    expect(album.asked("reload")).toBe(count + 1);
    await page.clock.fastForward(31_000);
    await expect.poll(() => album.asked("reload")).toBeGreaterThanOrEqual(count + 2);
    release("send");
    await expect.poll(album.titles).toEqual(album.names);
  });

  test("the time limit of a reload is for each page", async ({ page, request }) => {
    await page.clock.install();
    const album = await openLongAlbum(page, request, 260);
    await album.change();
    await expect(album.images).toHaveCount(200);
    await album.images.last().scrollIntoViewIfNeeded();
    await expect(album.images).toHaveCount(260);

    const releaseFirst = album.hold("reload");
    const reloads = album.asked("reload");
    const pages = album.asked("200");
    album.prepend();
    await album.change();
    await expect.poll(() => album.asked("reload")).toBeGreaterThanOrEqual(reloads + 1);
    const releaseSecond = album.hold("200");
    await album.change();
    await page.waitForTimeout(1500);
    await page.clock.fastForward(20_000);
    releaseFirst("send");
    await expect.poll(() => album.asked("200")).toBeGreaterThanOrEqual(pages + 1);
    await page.clock.fastForward(20_000);
    await page.waitForTimeout(500);
    expect(album.asked("reload")).toBe(reloads + 1);
    releaseSecond("send");
    await expect.poll(album.titles).toEqual(album.names);
  });

  test("an image whose date changes while scrolling is shown once", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 120);
    const release = album.hold("60");
    await album.images.last().scrollIntoViewIfNeeded();
    await expect.poll(() => album.asked("60")).toBeGreaterThanOrEqual(1);
    album.move(3, 80);
    release("send");
    await expect(page.getByTitle("image-119.png")).toBeVisible();
    await expect(page.getByTitle("image-3.png", { exact: true })).toHaveCount(1);
    await album.change();
    await expect.poll(() => album.asked("reload")).toBeGreaterThan(0);
    await expect.poll(album.titles).toEqual(album.names);
  });

  test("a delayed page cannot undo a refresh with the same cursor", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 260);
    await album.change();
    await expect(album.images).toHaveCount(200);
    const release = album.hold("200", true);
    await album.images.last().scrollIntoViewIfNeeded();
    await expect.poll(() => album.asked("200")).toBeGreaterThanOrEqual(1);

    // Keep the 200th photo unchanged while moving a later photo to the front.
    album.remove(5);
    album.move(202, 0, "2030-01-01T00:00:00Z");
    await album.change();
    await expect(album.images.first()).toHaveAttribute("title", "image-203.png");
    await expect.poll(() => album.asked("200")).toBeGreaterThanOrEqual(2);
    await expect.poll(album.titles).toEqual(album.names);
    const delivered = page.waitForResponse((r) => r.url().includes("gallery?cursor=200"));
    release("send");
    await (await delivered).finished();
    await page.evaluate(() =>
      new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    expect(await album.titles()).toEqual(album.names);
  });

  test("a photo moved beyond the first page stays open", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 260);
    await album.images.nth(3).click();
    await expect(page.getByText("4 / 60")).toBeVisible();
    album.move(3, 259, "2001-01-01T00:00:00Z");
    await album.change();
    await expect(page.getByText("260 / 260")).toBeVisible();
    await expect(page.locator("p", { hasText: "image-3.png" })).toBeVisible();
    expect(album.asked("lookup")).toBeGreaterThan(0);
  });

  test("removing the open photo does not scan the remaining pages", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 1000);
    await album.images.nth(3).click();
    await expect(page.getByText("4 / 60")).toBeVisible();
    album.remove(3);
    await album.change();
    await expect(album.images).toHaveCount(200);
    await expect(page.locator("p", { hasText: "image-3.png" })).toBeHidden();
    expect(album.asked("lookup")).toBeGreaterThan(0);
    expect(album.asked("200")).toBe(0);
  });

  test("a legacy album follows a re-dated photo into older pages", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 260, true);
    await album.images.nth(3).click();
    await expect(page.getByText("4 / 60")).toBeVisible();
    album.move(3, 259, "2001-01-01T00:00:00Z");
    await album.change();
    await expect(page.getByText("260 / 260")).toBeVisible();
    await expect(page.locator("p", { hasText: "image-3.png" })).toBeVisible();
    expect(album.asked("metadata")).toBeGreaterThan(0);
  });

  test("a legacy album keeps the last visible photo open across an upload", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 260, true);
    await album.change();
    await expect(album.images).toHaveCount(200);
    const release = album.hold("200");
    await album.images.last().click();
    await expect(page.getByText("200 / 200")).toBeVisible();
    await expect.poll(() => album.asked("200")).toBeGreaterThan(0);
    album.prepend();
    await album.change();
    await expect(page.getByText("201 / 261")).toBeVisible();
    await expect(page.locator("p", { hasText: "image-199.png" })).toBeVisible();
    expect(album.asked("metadata")).toBeGreaterThan(0);
    release("send");
  });

  test("a legacy metadata outage keeps the viewer open until recovery", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 260, true);
    await album.images.nth(3).click();
    await expect(page.getByText("4 / 60")).toBeVisible();
    album.move(3, 259, "2001-01-01T00:00:00Z");
    const metadata = /\/api\/files\/[a-f0-9]{24}$/;
    await page.route(metadata, (route) => route.fulfill({ status: 503 }), { times: 1 });
    const outage = page.waitForResponse((response) =>
      metadata.test(response.url()) && response.status() === 503,
    );
    await album.change();
    await outage;
    await album.change();
    await expect(page.getByText("260 / 260")).toBeVisible();
    await expect(page.locator("p", { hasText: "image-3.png" })).toBeVisible();
  });

  test("a server without the file filter does not cause a full scan", async ({ page, request }) => {
    const album = await openLongAlbum(page, request, 1000, true);
    await album.images.nth(3).click();
    await expect(page.getByText("4 / 60")).toBeVisible();
    album.remove(3);
    await album.change();
    await expect(page.locator("p", { hasText: "image-3.png" })).toBeHidden();
    await expect(album.images).toHaveCount(200);
    expect(album.asked("metadata")).toBeGreaterThan(0);
    expect(album.asked("200")).toBe(0);
  });

  test("the gallery file filter respects the selected album and timeline", async ({ request }) => {
    const folder = await createFolder(request, randomUUID());
    const other = await createFolder(request, randomUUID());
    const options = { mimeType: "image/png", parentId: folder.id };
    const file = await upload(request, "target.png", png(1, 2, 3), options);
    await upload(request, "other.png", png(4, 5, 6), options);
    const url = `/api/gallery?file_id=${file.id}`;
    const list = async (suffix = "") => (await (await request.get(url + suffix)).json()).files;
    expect(await list(`&folder_id=${folder.id}`)).toEqual([expect.objectContaining({ id: file.id })]);
    expect(await list(`&folder_id=${other.id}`)).toEqual([]);
    expect(await list()).toEqual([]);
    await request.put(`/api/folders/${folder.id}`, { data: { gallery_include: "include" } });
    expect(await list()).toEqual([expect.objectContaining({ id: file.id })]);
  });

  test("a stalled page offers retry", async ({ page, request }) => {
    await page.clock.install();
    await page.route(/\/events(\?|$)/, (route) => route.fulfill({ status: 204 }));
    const album = await openLongAlbum(page, request, 120);
    const release = album.hold("60");
    await album.images.last().scrollIntoViewIfNeeded();
    await expect.poll(() => album.asked("60")).toBeGreaterThanOrEqual(1);
    await page.clock.fastForward(31_000);
    await expect(page.getByText("Loading images timed out.")).toBeVisible();
    await page.getByRole("button", { name: "Retry" }).click();
    await expect.poll(album.titles).toEqual(album.names);
    release("send");
  });

  test("scroll observers are released on replacement and at the end", async ({ page, request }) => {
    await page.addInitScript(() => {
      const active = new Set<IntersectionObserver>();
      const update = () => document.documentElement.dataset.observers = String(active.size);
      window.IntersectionObserver = class extends IntersectionObserver {
        observe(target: Element) {
          if (target.id.startsWith("scroll-sentinel-")) {
            active.add(this);
            update();
          }
          super.observe(target);
        }
        disconnect() {
          active.delete(this);
          update();
          super.disconnect();
        }
      };
    });
    const album = await openLongAlbum(page, request, 260);
    const root = page.locator("html");
    await expect(root).toHaveAttribute("data-observers", "1");
    await album.change();
    await expect(album.images).toHaveCount(200);
    await expect(root).toHaveAttribute("data-observers", "1");
    await album.images.last().scrollIntoViewIfNeeded();
    await expect(album.images).toHaveCount(260);
    await expect(root).toHaveAttribute("data-observers", "0");
  });
});
