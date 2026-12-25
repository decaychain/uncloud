import { test, expect, Page, APIRequestContext } from "@playwright/test";
import { FRIEND, signInFriend } from "../helpers/friend";

const API = "/api/tasks";

async function removeAll(request: APIRequestContext) {
  for (const project of await (await request.get(`${API}/projects`)).json()) {
    await request.delete(`${API}/projects/${project.id}`);
  }
}

async function create(request: APIRequestContext, path: string, data: object): Promise<any> {
  const response = await request.post(`${API}/${path}`, { data });
  expect(response.ok(), await response.text()).toBeTruthy();
  return response.json();
}

const newProject = (request: APIRequestContext) => create(request, "projects", { name: "House" });

const newTask = (request: APIRequestContext, project: any, title: string, more: object = {}) =>
  create(request, `projects/${project.id}/tasks`, { title, ...more });

const readTask = async (request: APIRequestContext, task: any) =>
  (await request.get(`${API}/${task.id}`)).json();

async function open(page: Page, project: any, view: "List" | "Board") {
  await page.goto(`/tasks/project/${project.id}`);
  await page.getByRole("button", { name: view, exact: true }).click();
}

const detail = (page: Page) => page.locator("div.fixed.right-0.h-full");
const field = (page: Page, label: string) =>
  detail(page)
    .locator("div")
    .filter({ has: page.locator(":scope > label").getByText(label, { exact: true }) })
    .last()
    .locator("input, select, textarea, button")
    .first();

const dialog = (page: Page) => page.locator(".modal.modal-open");

async function drag(page: Page, from: { x: number; y: number }, to: { x: number; y: number }) {
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move((from.x + to.x) / 2, (from.y + to.y) / 2, { steps: 5 });
  await page.mouse.move(to.x, to.y, { steps: 5 });
  await page.mouse.up();
}

test.describe("Tasks", () => {
  test.beforeEach(async ({ request }) => removeAll(request));
  test.afterAll(async ({ request }) => removeAll(request));

  test("looking at a status note does not erase it", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Order paint");
    await request.put(`${API}/${task.id}`, { data: { status_note: "waiting for delivery" } });

    await open(page, project, "List");
    await page.getByText("Order paint").click();
    await expect(field(page, "Status Note")).toHaveValue("waiting for delivery");
    await field(page, "Status Note").click();
    await field(page, "Due Date").fill("2031-05-06");
    await expect.poll(async () => (await readTask(request, task)).due_date).toContain("2031-05-06");
    expect((await readTask(request, task)).status_note).toBe("waiting for delivery");

    await field(page, "Status Note").fill("arrives Friday");
    await field(page, "Status Note").blur();
    await expect.poll(async () => (await readTask(request, task)).status_note).toBe("arrives Friday");
  });

  test("leaving an untouched note keeps a live update", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    await request.put(`${API}/${task.id}`, { data: { status_note: "old" } });
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const note = field(page, "Status Note");
    await expect(note).toHaveValue("old");
    await note.click();
    await request.put(`${API}/${task.id}`, { data: { status_note: "new", priority: "high" } });
    await expect(field(page, "Priority")).toHaveValue("high");
    await note.blur();
    await expect(note).toHaveValue("new");
    expect((await readTask(request, task)).status_note).toBe("new");
  });

  test("untouched title and description follow remote edits on blur", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint", { description: "Front door" });
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    await panel.getByRole("heading", { name: "Paint" }).click();
    const title = panel.locator("input").first();
    await expect(title).toHaveValue("Paint");
    await title.focus();
    await request.put(`${API}/${task.id}`, { data: { title: "Repaint", priority: "high" } });
    await expect(field(page, "Priority")).toHaveValue("high");
    await title.blur();
    await expect(panel.getByRole("heading", { name: "Repaint" })).toBeVisible();

    await panel.getByText("Front door").click();
    const description = panel.locator("textarea").first();
    await expect(description).toHaveValue("Front door");
    await description.focus();
    await request.put(`${API}/${task.id}`, { data: { description: "Fence", priority: "low" } });
    await expect(field(page, "Priority")).toHaveValue("low");
    await description.blur();
    await expect(panel.getByText("Fence")).toBeVisible();
    expect(await readTask(request, task)).toMatchObject({ title: "Repaint", description: "Fence" });
  });

  test("text that could not be saved is saved on the next try", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint", { description: "Front door" });
    await request.put(`${API}/${task.id}`, { data: { status_note: "old" } });
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    const note = field(page, "Status Note");
    const edits = [
      { start: panel.getByRole("heading", { name: "Paint" }), input: panel.locator("input").first(), key: "title" },
      { start: panel.getByText("Front door"), input: panel.locator("textarea").first(), key: "description" },
      { start: note, input: note, key: "status_note" },
    ];
    let fail = true;
    await page.route(`**/tasks/${task.id}`, (route) =>
      fail && route.request().method() === "PUT" ? route.fulfill({ status: 500, body: "{}" }) : route.continue(),
    );
    for (const { start, input, key } of edits) {
      fail = true;
      await start.click();
      await input.fill(`New ${key}`);
      await input.blur();
      await expect(panel.locator(".alert-error")).toBeVisible();
      fail = false;
      await start.click();
      await expect(input).toHaveValue(`New ${key}`);
      await input.focus();
      await input.blur();
      await expect.poll(async () => (await readTask(request, task))[key]).toBe(`New ${key}`);
      await expect(panel.locator(".alert-error")).toHaveCount(0);
    }
  });

  for (const conflict of [false, true]) {
    test(conflict ? "a failed retry requires a choice after a competing edit" : "failed drafts survive unrelated refreshes", async ({ page, request }) => {
      const project = await newProject(request);
      const task = await newTask(request, project, "Paint");
      const path = `${API}/${task.id}`;
      await request.put(path, { data: { status_note: "old" } });
      await open(page, project, "List");
      await page.getByText("Paint", { exact: true }).click();
      const note = field(page, "Status Note");
      await expect(note).toHaveValue("old");
      await page.route(`**${path}`, route => route.fulfill({ status: 500, body: "{}" }), { times: 1 });
      await note.fill("local");
      await note.blur();
      await expect(detail(page).locator(".alert-error")).toBeVisible();

      if (conflict) await note.focus();
      await request.put(path, { data: conflict ? { priority: "high", status_note: "remote" } : { priority: "high" } });
      await expect(field(page, "Priority")).toHaveValue("high");
      await expect(note).toHaveValue("local");
      if (conflict) {
        await note.blur();
        await expect(detail(page).locator(".alert-error")).toContainText("remote");
        expect((await readTask(request, task)).status_note).toBe("remote");
        await detail(page).getByRole("button", { name: "Use my version" }).click();
      } else {
        await note.focus();
        await note.blur();
      }
      await expect.poll(async () => (await readTask(request, task)).status_note).toBe("local");
      await expect(detail(page).locator(".alert-error")).toHaveCount(0);
    });
  }

  test("a failed refresh keeps the text being typed", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    const path = `${API}/${task.id}`;
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const note = field(page, "Status Note");
    await expect(note).toBeEnabled();
    await note.fill("typed");

    let fail = true;
    await page.route(`**${path}`, (route) =>
      fail && route.request().method() === "GET" ? route.fulfill({ status: 502, body: "<html>" }) : route.continue(),
    );
    await request.put(path, { data: { priority: "high" } });
    const alert = detail(page).locator(".alert-error");
    await expect(alert).toContainText("Could not load the latest version");
    await expect(note).toHaveValue("typed");
    fail = false;
    await request.put(path, { data: { priority: "medium" } });
    await expect(field(page, "Priority")).toHaveValue("medium");
    await expect(alert).toHaveCount(0);
    await note.blur();
    await expect.poll(async () => (await readTask(request, task)).status_note).toBe("typed");

    await request.delete(path);
    await expect(alert).toContainText("This task was deleted");
  });

  test("comments being written survive the deletion of the task", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    await create(request, `${task.id}/comments`, { body: "Blue" });
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    await panel.getByPlaceholder("Write a comment...").fill("unsent comment");
    await panel.getByRole("button", { name: "Edit", exact: true }).click();
    await panel.locator("textarea").first().fill("Dark blue");
    await request.delete(`${API}/${task.id}`);
    await expect(panel).toContainText("This task was deleted");
    await expect(panel).toContainText("unsent comment");
    await expect(panel).toContainText("Dark blue");
    for (const left of [1, 0]) {
      await panel.getByRole("button", { name: "Discard draft" }).first().click();
      await expect(panel.getByRole("button", { name: "Discard draft" })).toHaveCount(left);
    }
  });

  test("comment and subtask drafts stay editable after a failed submission", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    const failOnce = (path: string) => page.route(`**${API}/${path}`, route =>
      route.fulfill({ status: 502, body: "{}" }), { times: 1 });
    const error = panel.locator(".alert-error");

    const comment = panel.getByPlaceholder("Write a comment...");
    await comment.fill("Blue");
    await failOnce(`${task.id}/comments`);
    await comment.press("Enter");
    await expect(error).toBeVisible();
    await expect(comment).toHaveValue("Blue");
    await comment.press("Enter");
    await expect(comment).toHaveValue("");
    await expect(panel.getByText("Blue", { exact: true })).toBeVisible();

    const [saved] = await (await request.get(`${API}/${task.id}/comments`)).json();
    await panel.getByRole("button", { name: "Edit", exact: true }).click();
    const edit = panel.locator("textarea").first();
    await edit.fill("Dark blue");
    await failOnce(`comments/${saved.id}`);
    const save = panel.getByRole("button", { name: "Save", exact: true });
    await save.click();
    await expect(error).toBeVisible();
    await expect(edit).toHaveValue("Dark blue");
    await save.click();
    await expect(panel.getByText("Dark blue", { exact: true })).toBeVisible();

    await panel.getByRole("button", { name: "+ Add", exact: true }).click();
    const title = panel.getByPlaceholder("Subtask title...");
    await title.fill("Buy brushes");
    await failOnce(`${task.id}/subtasks`);
    await title.press("Enter");
    await expect(error).toBeVisible();
    await expect(title).toHaveValue("Buy brushes");
    await title.press("Enter");
    await expect(title).toHaveCount(0);
    await expect(panel.getByText("Buy brushes", { exact: true })).toBeVisible();
    await expect(error).toHaveCount(0);
  });

  for (const kind of ["comments", "subtasks"]) {
    test(`holding Enter cannot duplicate ${kind} after a lost response`, async ({ page, request }) => {
      const project = await newProject(request);
      const task = await newTask(request, project, "Paint");
      const path = `${API}/${task.id}/${kind}`;
      await open(page, project, "List");
      await page.getByText("Paint", { exact: true }).click();
      const panel = detail(page);
      if (kind === "subtasks") {
        await panel.getByRole("button", { name: "+ Add", exact: true }).click();
      }
      const input = panel.getByPlaceholder(kind === "comments" ? "Write a comment..." : "Subtask title...");
      await input.fill("Buy brushes");

      let posts = 0;
      await page.route(`**${path}`, async route => {
        if (route.request().method() !== "POST") return route.continue();
        if (++posts > 1) return route.continue();
        // Let the server commit the first submission but lose its response.
        const response = await route.fetch();
        expect(response.status()).toBe(201);
        await route.abort();
      });
      await page.keyboard.down("Enter");
      await expect(panel.locator(".alert-error")).toBeVisible();
      await expect(input).toBeFocused();
      await expect(input).toBeEditable();
      // A second keydown without keyup sets KeyboardEvent.repeat.
      await page.keyboard.down("Enter");
      await page.keyboard.up("Enter");

      // A fresh press should still submit a deliberate follow-up.
      await input.fill("Buy paint");
      await input.press("Enter");
      await expect(panel.getByText("Buy paint", { exact: true })).toBeVisible();
      expect(posts).toBe(2);
      const count = kind === "comments"
        ? (await (await request.get(path)).json()).length
        : (await readTask(request, task)).subtask_count;
      expect(count).toBe(2);
    });
  }

  for (const place of ["list", "section", "board", "new section"]) {
    test(`pressing Enter again does not add twice: ${place}`, async ({ page, request }) => {
      const project = await newProject(request);
      const kind = place === "new section" ? "sections" : "tasks";
      const path = `${API}/projects/${project.id}/${kind}`;
      if (place === "section" || place === "list") {
        await create(request, `projects/${project.id}/sections`, { name: "Kitchen" });
        await newTask(request, project, "Unsectioned task");
      }
      await open(page, project, place === "board" ? "Board" : "List");

      let posts = 0;
      let release = () => {};
      await page.route(`**${path}`, async (route) => {
        if (route.request().method() !== "POST") return route.continue();
        posts += 1;
        await new Promise<void>((resolve) => { release = resolve; });
        await (posts === 1 ? route.fulfill({ status: 502, body: "{}" }) : route.continue());
      });
      const add = {
        list: page.getByText("+ Add task").last(),
        section: page.getByText("+ Add task").first(),
        board: page.getByTitle("Add a task").first(),
        "new section": page.getByText("+ New section"),
      }[place]!;
      const competing = place === "board" ? page.getByTitle("Add a task").last()
        : place === "new section" ? null : page.getByText("+ Add task").first();
      await add.click();
      const input = page.getByPlaceholder(kind === "tasks" ? "Task title..." : "Section name...");
      await input.click();
      await page.keyboard.type("Milk");

      for (const attempt of [1, 2]) {
        const sent = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith(path));
        await page.keyboard.down("Enter");
        await sent;
        await expect(input).not.toBeEditable();
        if (competing) await expect(competing).toBeDisabled();
        await page.keyboard.up("Enter");
        await page.keyboard.press("Enter");
        await page.keyboard.press("Escape");
        await page.keyboard.down("Enter");
        release();
        if (attempt === 1) {
          await expect(page.locator(".alert-error")).toBeVisible();
          await expect(input).toBeEditable();
          if (competing) await expect(competing).toBeEnabled();
          await expect(input).toBeFocused();
          await expect(input).toHaveValue("Milk");
          await page.keyboard.down("Enter");
        } else {
          await expect(input).toHaveCount(0);
        }
        await page.keyboard.up("Enter");
        expect(posts).toBe(attempt);
      }
      const added = (await (await request.get(path)).json()).filter((x: any) => (x.title ?? x.name) === "Milk");
      expect(added).toHaveLength(1);
      if (place === "section") expect(added[0].section_id).toBeTruthy();
      await expect(page.locator(".alert-error")).toHaveCount(0);
    });
  }

  for (const place of ["Board", "List", "new section"] as const) {
    for (const fail of [true, false]) {
      test(`quick-add stays in its project on ${fail ? "failure" : "success"}: ${place}`, async ({ page, request }) => {
        const project = await newProject(request);
        const other = await create(request, "projects", { name: "Other" });
        await newTask(request, other, "Other task");
        const section = place === "new section";
        const path = `${API}/projects/${project.id}/${section ? "sections" : "tasks"}`;
        await open(page, project, section ? "List" : place);

        let release!: () => void;
        const pending = new Promise<void>((resolve) => { release = resolve; });
        let first = true;
        await page.route(`**${path}`, async (route) => {
          if (!first || route.request().method() !== "POST") return route.continue();
          first = false;
          await pending;
          await (fail ? route.fulfill({ status: 502, body: "{}" }) : route.continue());
        });
        const add = section ? page.getByText("+ New section")
          : place === "Board" ? page.getByTitle("Add a task").first() : page.getByText("+ Add task").last();
        const input = page.getByPlaceholder(section ? "Section name..." : "Task title...");
        await add.click();
        await input.fill("House draft");
        const saved = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith(path));
        await input.press("Enter");
        try {
          await expect(input).not.toBeEditable();
          await page.getByRole("link", { name: "Other", exact: true }).click();
          await expect(page.getByText("Other task", { exact: true })).toBeVisible();
          await expect(input).toHaveCount(0);
          await add.click();
          await input.fill("Other draft");
        } finally {
          release();
        }
        await (await saved).finished();
        await expect(input).toHaveValue("Other draft");
        await expect(page.getByText("House draft", { exact: true })).toHaveCount(0);
        await expect(page.locator(".alert-error")).toHaveCount(0);

        await page.getByRole("link", { name: "House", exact: true }).click();
        if (fail) {
          await expect(page.locator(".alert-error")).toBeVisible();
          await expect(input).toHaveValue("House draft");
          await expect(input).toBeEditable();
          await input.press("Enter");
        }
        await expect(page.getByText("House draft", { exact: true })).toBeVisible();
        await expect(input).toHaveCount(0);
        const rows = await (await request.get(path)).json();
        expect(rows.filter((x: any) => (x.title ?? x.name) === "House draft")).toHaveLength(1);
      });
    }
  }

  async function twoProjects(request: APIRequestContext) {
    const house = await newProject(request);
    const other = await create(request, "projects", { name: "Other" });
    await newTask(request, house, "House task");
    await newTask(request, other, "Other task");
    return { house, other };
  }

  const projectLink = (page: Page, name: string) => page.getByRole("link", { name, exact: true });

  test("a retained panel recovers drafts when its project disappears and the task read fails", async ({ page, request }) => {
    const { house, other } = await twoProjects(request);
    const path = `${API}/projects/${house.id}`;
    const [task] = await (await request.get(`${path}/tasks`)).json();
    await open(page, house, "List");
    await page.getByText("House task", { exact: true }).click();
    const panel = detail(page);
    await panel.getByPlaceholder("Write a comment...").fill("unfinished");
    await projectLink(page, "Other").click();
    await expect(page.getByText("Other task", { exact: true })).toBeVisible();

    await page.route(`**${API}/${task.id}`, (route) => route.fulfill({ status: 502, body: "{}" }));
    expect((await request.delete(path)).ok()).toBeTruthy();
    await expect(projectLink(page, "House")).toHaveCount(0);
    await expect(panel).toContainText("you no longer have access");
    await expect(panel).toContainText("unfinished");
    await expect(field(page, "Priority")).toHaveCount(0);
    await panel.getByRole("button", { name: "Close" }).click();
    await expect(panel).toHaveCount(0);
    await expect(page).toHaveURL(new RegExp(`/tasks/project/${other.id}$`));
    await expect(page.getByText("Other task", { exact: true })).toBeVisible();
  });

  test("a viewer cannot edit when the next project's metadata fails to load", async ({ request, browser, baseURL }) => {
    const friend = await signInFriend(request, baseURL!);
    const context = await browser.newContext({ baseURL, storageState: await friend.storageState() });
    try {
      const me = await (await friend.get("/api/auth/me")).json();
      const { house, other } = await twoProjects(request);
      for (const project of [house, other]) {
        await create(request, `projects/${project.id}/members`, { user_id: me.id, permission: "viewer" });
      }
      const page = await context.newPage();
      await open(page, house, "List");
      await expect(page.getByText("View only")).toBeVisible();
      await page.route(`**${API}/projects/${other.id}`, (route) => route.fulfill({ status: 502, body: "{}" }));
      await projectLink(page, "Other").click();
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      await expect(page.getByText("+ Add task")).toHaveCount(0);
      await expect(page.getByText("+ New section")).toHaveCount(0);

      // A quick-add field already open when access changes keeps its text.
      await page.unroute(`**${API}/projects/${other.id}`);
      const member = `${API}/projects/${other.id}/members/${me.id}`;
      await request.put(member, { data: { permission: "editor" } });
      await page.getByText("+ Add task").click();
      const draft = page.getByPlaceholder("Task title...");
      await draft.fill("unfinished");
      await request.put(member, { data: { permission: "viewer" } });
      await expect(page.getByText("View only")).toBeVisible();
      await expect(draft).toHaveValue("unfinished");
      await expect(draft).not.toBeEditable();
    } finally {
      await context.close();
      await friend.dispose();
    }
  });

  // Capture the server response before the change, then deliver it afterwards.
  async function holdSnapshot(page: Page, path: string) {
    let release!: () => void;
    const pending = new Promise<void>((resolve) => { release = resolve; });
    let held = false;
    await page.route(path, async (route) => {
      const response = await route.fetch();
      held = true;
      await pending;
      await route.fulfill({ response });
    }, { times: 1 });
    return { release, held: () => held };
  }

  test("a delayed retry cannot restore editing after a live demotion", async ({ browser, request, baseURL }) => {
    const friend = await signInFriend(request, baseURL!);
    const context = await browser.newContext({ baseURL, storageState: await friend.storageState() });
    try {
      const me = await (await friend.get("/api/auth/me")).json();
      const { house, other } = await twoProjects(request);
      for (const project of [house, other]) {
        await create(request, `projects/${project.id}/members`, { user_id: me.id, permission: "editor" });
      }
      const page = await context.newPage();
      await open(page, house, "List");
      const add = page.getByText("+ Add task");
      await expect(add).toBeVisible();
      const path = `${API}/projects/${other.id}`;
      await page.route(`**${path}/tasks**`, (r) => r.fulfill({ status: 502, body: "{}" }), { times: 1 });
      await projectLink(page, "Other").click();
      await expect(page.getByRole("heading", { name: "Other", exact: true })).toBeVisible();
      const snapshot = await holdSnapshot(page, `**${path}`);
      const late = page.waitForResponse((r) => r.url().endsWith(path));
      try {
        await page.getByRole("button", { name: "Retry" }).click();
        await expect.poll(snapshot.held).toBe(true);
        await expect(add).toBeVisible();
        await request.put(`${path}/members/${me.id}`, { data: { permission: "viewer" } });
        await expect(page.getByText("View only")).toBeVisible();
        await expect(add).toHaveCount(0);
      } finally {
        snapshot.release();
      }
      await (await late).finished();
      await page.waitForTimeout(300);
      await expect(page.getByText("View only")).toBeVisible();
      await expect(add).toHaveCount(0);
    } finally {
      await context.close();
      await friend.dispose();
    }
  });

  // Holds the answers to matching reads back until released.
  async function holdReads(page: Page, url: RegExp) {
    let release!: () => void;
    const released = new Promise<void>((resolve) => { release = resolve; });
    let held = 0;
    await page.route(url, async (route) => {
      if (route.request().method() !== "GET") return route.continue();
      held += 1;
      await released;
      await route.continue();
    });
    return { release, held: () => held };
  }

  test("a queued update replaces a stalled read without another event", async ({ page, request }) => {
    const { house, other } = await twoProjects(request);
    await page.clock.install();
    await open(page, house, "List");
    await expect(page.getByText("House task", { exact: true })).toBeVisible();
    const path = `${API}/projects/${other.id}`;
    const first = await holdSnapshot(page, `**${path}/tasks**`);
    try {
      await projectLink(page, "Other").click();
      await expect.poll(first.held).toBe(true);
      await newTask(request, other, "Queued");
      // Seeing the rename confirms the live events arrived before time advances.
      await request.put(path, { data: { name: "Renamed" } });
      await expect(page.getByRole("heading", { name: "Renamed" })).toBeVisible();
      await page.clock.fastForward(31_000);
      await expect(page.getByText("Queued", { exact: true })).toBeVisible();
    } finally {
      first.release();
    }
    await page.waitForTimeout(300);
    await expect(page.getByText("Queued", { exact: true })).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
  });

  test("a stalled initial load retries once and then waits for Retry", async ({ page, request }) => {
    const { house, other } = await twoProjects(request);
    await page.clock.install();
    await open(page, house, "Board");
    await expect(page.getByText("House task", { exact: true })).toBeVisible();
    const reads = await holdReads(page, new RegExp(`/projects/${other.id}/tasks`));
    const retry = page.getByRole("button", { name: "Retry" });
    try {
      await projectLink(page, "Other").click();
      await expect.poll(reads.held).toBe(1);
      await page.clock.fastForward(31_000);
      await expect.poll(reads.held).toBe(2);
      await expect(page.getByRole("alert")).toContainText("timed out");
      await page.clock.fastForward(31_000);
      await expect(retry).toBeEnabled();
      expect(reads.held()).toBe(2);
    } finally {
      reads.release();
    }
    await retry.click();
    await expect(page.getByText("Other task", { exact: true })).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
  });

  test("busy project metadata still loads permissions and the default view", async ({ page, request }) => {
    const project = await create(request, "projects", { name: "Lister", default_view: "list" });
    await page.goto("/tasks");
    await expect(projectLink(page, "Lister")).toBeVisible();
    await page.evaluate(() => localStorage.removeItem("tasks-view-mode"));
    const path = `${API}/projects/${project.id}`;
    const initial = await holdSnapshot(page, `**${path}`);
    await page.route(`**${API}/projects`, async (route) => {
      const response = await route.fetch();
      await new Promise((resolve) => setTimeout(resolve, 650));
      await route.fulfill({ response });
    });
    await projectLink(page, "Lister").click();
    await expect.poll(initial.held).toBe(true);
    let busy = true;
    const changes = (async () => {
      let count = 0;
      while (busy) {
        await create(request, `projects/${project.id}/labels`, { name: `Label ${count++}`, color: "#3B82F6" });
        await new Promise((resolve) => setTimeout(resolve, 200));
      }
    })();
    try {
      await expect(page.getByRole("heading", { name: "Lister" })).toBeVisible({ timeout: 3500 });
      await expect(page.getByText("+ New section")).toBeVisible();
      await page.getByRole("button", { name: "Labels", exact: true }).click();
      await expect(page.getByRole("button", { name: "Label 0", exact: true })).toBeVisible();
    } finally {
      busy = false;
      initial.release();
      await changes;
    }
    await request.put(path, { data: { name: "Latest" } });
    await expect(page.getByRole("heading", { name: "Latest" })).toBeVisible();
  });

  test("the default view applies although a change arrives while loading", async ({ page, request }) => {
    const project = await create(request, "projects", { name: "Lister", default_view: "list" });
    await page.goto("/tasks");
    await page.evaluate(() => localStorage.removeItem("tasks-view-mode"));
    const reads = await holdReads(page, new RegExp(`/projects/${project.id}$`));
    await projectLink(page, "Lister").click();
    await expect.poll(reads.held).toBe(1);
    await create(request, `projects/${project.id}/labels`, { name: "Garden", color: "#3B82F6" });
    await expect(page.getByRole("heading", { name: "Lister", exact: true })).toBeVisible();
    await expect(page.getByText("+ New section")).toBeVisible();
    reads.release();
    await page.waitForTimeout(300);
    await expect(page.getByText("+ New section")).toBeVisible();

    // A later change of the default leaves an open view alone.
    await request.put(`${API}/projects/${project.id}`, { data: { default_view: "board", name: "Renamed" } });
    await expect(page.getByRole("heading", { name: "Renamed", exact: true })).toBeVisible();
    await expect(page.getByText("+ New section")).toBeVisible();
  });

  test("a slow answer does not put another project's name on the page", async ({ page, request }) => {
    const { house, other } = await twoProjects(request);
    const reads = await holdReads(page, new RegExp(`/projects/${house.id}$`));
    await page.goto(`/tasks/project/${house.id}`);
    await expect.poll(reads.held).toBeGreaterThan(0);
    await projectLink(page, "Other").click();
    await expect(page.getByRole("heading", { name: "Other", exact: true })).toBeVisible();
    const late = page.waitForResponse((r) => r.url().endsWith(`/projects/${house.id}`));
    reads.release();
    await (await late).finished();
    await page.waitForTimeout(300);
    await expect(page.getByRole("heading", { name: "Other", exact: true })).toBeVisible();
    await expect(page.getByRole("heading", { name: "House", exact: true })).toHaveCount(0);

    // Nor may the previous project's name and settings stay while one loads.
    await page.unrouteAll({ behavior: "wait" });
    const next = await holdReads(page, new RegExp(`/projects/${house.id}$`));
    await projectLink(page, "House").click();
    await expect.poll(next.held).toBeGreaterThan(0);
    await expect(page.getByRole("heading", { name: "Other", exact: true })).toHaveCount(0);
    next.release();
    await expect(page.getByRole("heading", { name: "House", exact: true })).toBeVisible();
    expect((await (await request.get(`${API}/projects/${other.id}`)).json()).name).toBe("Other");
  });

  for (const view of ["Board", "List"] as const) {
    test(`a confirmed deletion survives a failed task refresh: ${view}`, async ({ page, request }) => {
      const project = await newProject(request);
      const task = await newTask(request, project, "Paint");
      await newTask(request, project, "Keep");
      await open(page, project, view);
      const row = page.getByText("Paint", { exact: true });
      await row.click();
      await detail(page).getByRole("button", { name: "Delete task" }).click();
      const path = `${API}/projects/${project.id}/tasks`;
      await page.route(`**${path}**`, (route) => route.fulfill({ status: 502, body: "{}" }));
      const refresh = page.waitForResponse((r) => r.url().includes(path) && r.status() === 502);
      await detail(page).getByRole("button", { name: "Delete", exact: true }).click();
      await refresh;
      await expect(detail(page)).toHaveCount(0);
      expect((await request.get(`${API}/${task.id}`)).status()).toBe(404);
      await expect(row).toHaveCount(0);
      await expect(page.getByText("Keep", { exact: true })).toBeVisible();
    });

    test(`a delayed retry cannot resurrect a deleted task without live events: ${view}`, async ({ page, request }) => {
      const { house, other } = await twoProjects(request);
      await page.route("**/api/events*", (route) => route.abort());
      await open(page, house, view);
      await expect(page.getByText("House task", { exact: true })).toBeVisible();
      const path = `${API}/projects/${other.id}`;
      await page.route(`**${path}`, (r) => r.fulfill({ status: 502, body: "{}" }), { times: 1 });
      await projectLink(page, "Other").click();
      const row = page.getByText("Other task", { exact: true });
      await expect(row).toBeVisible();
      const snapshot = await holdSnapshot(page, `**${path}/tasks**`);
      try {
        await page.getByRole("button", { name: "Retry" }).click();
        await expect.poll(snapshot.held).toBe(true);
        await expect(page.getByRole("alert")).toHaveCount(0);
        await row.click();
        await detail(page).getByRole("button", { name: "Delete task" }).click();
        const refreshed = page.waitForResponse((r) => r.url().includes(`${path}/tasks`));
        await detail(page).getByRole("button", { name: "Delete", exact: true }).click();
        await (await refreshed).finished();
        await expect(row).toHaveCount(0);
      } catch (error) {
        snapshot.release();
        throw error;
      }
      const late = page.waitForResponse((r) => r.url().includes(`${path}/tasks`));
      snapshot.release();
      await (await late).finished();
      await page.waitForTimeout(300);
      await expect(row).toHaveCount(0);
    });

    test(`one live event makes one recovery request for tasks: ${view}`, async ({ page, request }) => {
      const { house, other } = await twoProjects(request);
      await open(page, house, view);
      await expect(page.getByText("House task", { exact: true })).toBeVisible();
      let reads = 0;
      await page.route(`**${API}/projects/${other.id}/tasks**`, (route) => {
        reads += 1;
        return reads === 2 ? route.continue() : route.fulfill({ status: 502, body: "{}" });
      });
      await projectLink(page, "Other").click();
      await expect(page.getByRole("alert")).toContainText("Could not load the tasks");
      await newTask(request, other, "Later task");
      await expect(page.getByText("Later task", { exact: true })).toBeVisible();
      await expect(page.getByRole("alert")).toHaveCount(0);
      expect(reads).toBe(2);
    });

    test(`busy failed reads keep Retry visible until recovery: ${view}`, async ({ page, request }) => {
      const { house, other } = await twoProjects(request);
      await open(page, house, view);
      await expect(page.getByText("House task", { exact: true })).toBeVisible();
      let failures = 0;
      let failing = true;
      await page.route(`**${API}/projects/${other.id}/tasks**`, async (route) => {
        if (!failing) return route.continue();
        await newTask(request, other, `Update ${++failures}`);
        await new Promise((resolve) => setTimeout(resolve, 400));
        await route.fulfill({ status: 502, body: "{}" });
      });
      await projectLink(page, "Other").click();
      const alert = page.getByRole("alert");
      await expect.poll(() => failures).toBeGreaterThan(2);
      await expect(alert).toContainText("HTTP 502");
      await expect(alert.getByRole("button", { name: "Retry" })).toBeEnabled();
      failing = false;
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      await expect(alert).toHaveCount(0);
    });

    test(`a busy project loads and updates on a slow connection: ${view}`, async ({ page, request }) => {
      const { house, other } = await twoProjects(request);
      await open(page, house, view);
      await expect(page.getByText("House task", { exact: true })).toBeVisible();
      let running = 0;
      let most = 0;
      await page.route(`**${API}/projects/${other.id}/tasks**`, async (route) => {
        most = Math.max(most, ++running);
        const response = await route.fetch();
        await new Promise((resolve) => setTimeout(resolve, 700));
        running -= 1;
        await route.fulfill({ response });
      });
      let busy = true;
      let added = 0;
      const changes = (async () => {
        while (busy) {
          await newTask(request, other, `Bulk ${added++}`);
          await new Promise((resolve) => setTimeout(resolve, 250));
        }
      })();
      try {
        await projectLink(page, "Other").click();
        await expect(page.getByText("Other task", { exact: true })).toBeVisible({ timeout: 3000 });
        const next = `Bulk ${added}`;
        await expect(page.getByText(next, { exact: true })).toBeVisible({ timeout: 4000 });
      } finally {
        busy = false;
        await changes;
      }
      await expect(page.getByText(`Bulk ${added - 1}`, { exact: true })).toBeVisible();
      expect(most).toBe(1);
    });

    test(`a good answer counts although the next one fails: ${view}`, async ({ page, request }) => {
      const { other } = await twoProjects(request);
      await open(page, other, view);
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      let reads = 0;
      let release!: () => void;
      const pending = new Promise<void>((resolve) => { release = resolve; });
      await page.route(`**${API}/projects/${other.id}/tasks**`, async (route) => {
        reads += 1;
        if (reads > 1) return route.fulfill({ status: 502, body: "{}" });
        const response = await route.fetch();
        await pending;
        await route.fulfill({ response });
      });
      await newTask(request, other, "First");
      await expect.poll(() => reads).toBe(1);
      await newTask(request, other, "Second");
      await page.waitForTimeout(300);
      release();
      await expect(page.getByText("First", { exact: true })).toBeVisible();
      await expect.poll(() => reads).toBe(2);
      await page.waitForTimeout(300);
      await expect(page.getByText("First", { exact: true })).toBeVisible();
      await expect(page.getByRole("alert")).toHaveCount(0);
    });

    test(`a project that failed to load can be retried: ${view}`, async ({ page, request }) => {
      const { house, other } = await twoProjects(request);
      await open(page, house, view);
      const project = `**${API}/projects/${other.id}`;
      const tasks = `**${API}/projects/${other.id}/tasks**`;
      const fail = (route: any) => route.fulfill({ status: 502, body: "{}" });
      const alert = page.getByRole("alert");
      const add = page.getByRole("button", { name: "+ Add task" }).or(page.getByTitle("Add a task")).first();
      await expect(add).toBeVisible();

      await page.route(project, fail);
      await projectLink(page, "Other").click();
      await expect(alert).toContainText("Could not load this project");
      await expect(alert).toContainText("HTTP 502");
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      await expect(add).toHaveCount(0);

      // Another failure keeps the message and the tasks.
      const again = page.waitForResponse((r) => r.url().endsWith(`/projects/${other.id}`));
      await alert.getByRole("button", { name: "Retry" }).click();
      await (await again).finished();
      await expect(alert.getByRole("button", { name: "Retry" })).toBeEnabled();
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();

      await page.unroute(project);
      await alert.getByRole("button", { name: "Retry" }).click();
      await expect(alert).toHaveCount(0);
      await expect(page.getByRole("heading", { name: "Other", exact: true })).toBeVisible();
      await expect(add).toBeVisible();

      // Everything failing is still one message.
      await projectLink(page, "House").click();
      await expect(page.getByText("House task", { exact: true })).toBeVisible();
      await page.route(project, fail);
      await page.route(tasks, fail);
      await projectLink(page, "Other").click();
      await expect(alert).toHaveCount(1);
      await expect(page.getByText("Other task", { exact: true })).toHaveCount(0);
      await page.unroute(project);
      await alert.getByRole("button", { name: "Retry" }).click();
      await expect(alert).toContainText("Could not load the tasks");
      await page.unroute(tasks);
      await alert.getByRole("button", { name: "Retry" }).click();
      await expect(alert).toHaveCount(0);
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      await expect(add).toBeVisible();

      // The message does not follow to another project.
      await projectLink(page, "House").click();
      await expect(page.getByText("House task", { exact: true })).toBeVisible();
      await page.route(project, fail);
      await projectLink(page, "Other").click();
      await expect(alert).toHaveCount(1);
      await projectLink(page, "House").click();
      await expect(page.getByText("House task", { exact: true })).toBeVisible();
      await expect(alert).toHaveCount(0);
      await expect(add).toBeVisible();
    });

    test(`the next change loads a project that failed: ${view}`, async ({ page, request }) => {
      const { house, other } = await twoProjects(request);
      await open(page, house, view);
      const paths = [`**${API}/projects/${other.id}`, `**${API}/projects/${other.id}/tasks**`];
      for (const path of paths) await page.route(path, (route) => route.fulfill({ status: 502, body: "{}" }));
      await projectLink(page, "Other").click();
      await expect(page.getByRole("alert")).toHaveCount(1);
      for (const path of paths) await page.unroute(path);
      await newTask(request, other, "Later task");
      await expect(page.getByText("Later task", { exact: true })).toBeVisible();
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      await expect(page.getByRole("alert")).toHaveCount(0);
      await expect(page.getByRole("heading", { name: "Other", exact: true })).toBeVisible();
    });

    test(`a slow reload stays in its project: ${view}`, async ({ page, request }) => {
      const { house } = await twoProjects(request);
      await open(page, house, view);
      await page.getByText("House task", { exact: true }).click();
      await expect(field(page, "Priority")).toBeEnabled();
      const url = new RegExp(`/projects/${house.id}/tasks`);
      const reads = await holdReads(page, url);
      await field(page, "Priority").selectOption("high");
      await expect.poll(reads.held).toBeGreaterThan(0);
      await projectLink(page, "Other").click();
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      await expect(detail(page)).toHaveCount(0);
      const late = page.waitForResponse((r) => url.test(r.url()));
      reads.release();
      await (await late).finished();
      await page.waitForTimeout(300);
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      await expect(page.getByText("House task", { exact: true })).toHaveCount(0);
    });

    test(`unsaved text stays open when switching projects: ${view}`, async ({ page, request }) => {
      const { house, other } = await twoProjects(request);
      await create(request, `projects/${other.id}/labels`, { name: "Garden", color: "#3B82F6" });
      await open(page, house, view);
      await page.getByText("House task", { exact: true }).click();
      const comment = detail(page).getByPlaceholder("Write a comment...");
      await comment.fill("unfinished");
      await projectLink(page, "Other").click();
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
      await expect(comment).toHaveValue("unfinished");
      await expect(detail(page).getByRole("heading", { name: "House task" })).toBeVisible();

      // It still follows its own project.
      const [task] = await (await request.get(`${API}/projects/${house.id}/tasks`)).json();
      await request.put(`${API}/${task.id}`, { data: { priority: "high" } });
      await expect(field(page, "Priority")).toHaveValue("high");

      await comment.press("Enter");
      await expect(detail(page)).toHaveCount(0);
      const comments = await (await request.get(`${API}/${task.id}/comments`)).json();
      expect(comments.map((c: any) => c.body)).toEqual(["unfinished"]);
      await page.getByRole("button", { name: "Labels" }).click();
      await expect(page.getByRole("button", { name: "Garden" })).toBeVisible();
    });

    test(`labels survive a failed request in the panel: ${view}`, async ({ page, request }) => {
      const project = await newProject(request);
      await create(request, `projects/${project.id}/labels`, { name: "Garden", color: "#3B82F6" });
      await newTask(request, project, "House task");
      await open(page, project, view);
      await page.getByRole("button", { name: "Labels" }).click();
      await expect(page.getByRole("button", { name: "Garden" })).toBeVisible();
      await page.route(new RegExp(`/projects/${project.id}/labels$`), (route) => route.abort());
      await page.getByText("House task", { exact: true }).click();
      await expect(field(page, "Priority")).toBeEnabled();
      const saved = page.waitForResponse((r) => r.request().method() === "PUT");
      await field(page, "Priority").selectOption("high");
      await (await saved).finished();
      await page.waitForTimeout(300);
      await expect(page.getByRole("button", { name: "Garden" })).toBeVisible();
    });

    test(`a label filter ends with its project: ${view}`, async ({ page, request }) => {
      const { house } = await twoProjects(request);
      await create(request, `projects/${house.id}/labels`, { name: "Garden", color: "#3B82F6" });
      await open(page, house, view);
      await page.getByRole("button", { name: "Labels" }).click();
      await page.getByRole("button", { name: "Garden" }).click();
      await expect(page.getByText("House task", { exact: true })).toHaveCount(0);
      await projectLink(page, "Other").click();
      await expect(page.getByText("Other task", { exact: true })).toBeVisible();
    });
  }

  test("the cursor stays in the field while a comment or subtask is sent", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    let release = () => {};
    let status = 0;
    await page.route(new RegExp(`${API}/${task.id}/(comments|subtasks)$`), async (route) => {
      if (route.request().method() !== "POST") return route.continue();
      await new Promise<void>((resolve) => { release = resolve; });
      await (status ? route.fulfill({ status, body: "{}" }) : route.continue());
    });
    const sending = () => page.waitForRequest((r) => r.method() === "POST" && r.url().includes(task.id));

    const comment = panel.getByPlaceholder("Write a comment...");
    await comment.click();
    for (const text of ["First", "Second"]) {
      await page.keyboard.type(text);
      const sent = sending();
      await page.keyboard.press("Enter");
      await sent;
      await expect(comment).not.toBeEditable();
      await page.keyboard.type("lost");
      await expect(comment).toHaveValue(text);
      release();
      await expect(comment).toHaveValue("");
      await expect(comment).toBeEditable();
      await expect(comment).toBeFocused();
    }

    status = 502;
    await panel.getByRole("button", { name: "+ Add", exact: true }).click();
    const title = panel.getByPlaceholder("Subtask title...");
    await title.click();
    await page.keyboard.type("Buy brushes");
    const sent = sending();
    await page.keyboard.press("Enter");
    await sent;
    await expect(title).not.toBeEditable();
    await page.keyboard.press("Escape");
    release();
    await expect(panel.locator(".alert-error")).toBeVisible();
    await expect(title).toHaveValue("Buy brushes");
    await expect(title).toBeFocused();
  });

  for (const kind of ["comment", "edited comment", "subtask"]) {
    test(`a pending ${kind} survives project deletion`, async ({ page, request }) => {
      const project = await newProject(request);
      const task = await newTask(request, project, "Paint");
      const comment = await create(request, `${task.id}/comments`, { body: "Blue" });
      await open(page, project, "List");
      await page.getByText("Paint", { exact: true }).click();
      const panel = detail(page);
      const path = kind === "edited comment"
        ? `${API}/comments/${comment.id}`
        : `${API}/${task.id}/${kind === "subtask" ? "subtasks" : "comments"}`;
      const method = kind === "edited comment" ? "PUT" : "POST";
      let release!: () => void;
      const wait = new Promise<void>(resolve => { release = resolve; });
      await page.route(`**${path}`, async route => {
        if (route.request().method() !== method) return route.continue();
        await wait;
        await route.fulfill({ status: 404, body: "{}" });
      });
      const started = page.waitForRequest(r => r.url().endsWith(path) && r.method() === method);
      const finished = page.waitForResponse(r => r.url().endsWith(path) && r.request().method() === method);
      try {
        if (kind === "comment") {
          await panel.getByPlaceholder("Write a comment...").fill("unfinished");
          await panel.getByRole("button", { name: "Send" }).click();
        } else if (kind === "edited comment") {
          await panel.getByRole("button", { name: "Edit", exact: true }).click();
          await panel.locator("textarea").first().fill("unfinished");
          await panel.getByRole("button", { name: "Save", exact: true }).click();
        } else {
          await panel.getByRole("button", { name: "+ Add", exact: true }).click();
          const title = panel.getByPlaceholder("Subtask title...");
          await title.fill("unfinished");
          await title.press("Enter");
        }
        await started;
        await request.delete(`${API}/projects/${project.id}`);
        await expect(panel).toContainText("This task was deleted");
        await expect(panel).toContainText("unfinished");
      } finally {
        release();
      }
      await finished;
      await expect(panel).toContainText("unfinished");
      await panel.getByRole("button", { name: "Discard draft" }).click();
      await expect(page).toHaveURL(/\/tasks$/);
    });
  }

  test("an unfinished subtask survives project loss even if the task refresh fails", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    await panel.getByRole("button", { name: "+ Add", exact: true }).click();
    await panel.getByPlaceholder("Subtask title...").fill("Buy brushes");
    await page.route(`**${API}/${task.id}`, route => route.fulfill({ status: 502, body: "{}" }));
    await request.delete(`${API}/projects/${project.id}`);
    await expect(panel).toContainText("This task was deleted");
    await expect(panel).toContainText("Buy brushes");
    await expect(panel.locator("input")).toHaveCount(0);
    await panel.getByRole("button", { name: "Close" }).click();
    await expect(page).toHaveURL(/\/tasks$/);
  });

  for (const how of ["removed from", "deleted"]) {
    test(`unsaved text stays when the project is ${how === "deleted" ? "deleted" : "lost"}`, async ({ browser, request, baseURL }) => {
      const friend = await signInFriend(request, baseURL!);
      const project = await newProject(request);
      await newTask(request, project, "Paint");
      const me = await (await friend.get("/api/auth/me")).json();
      await create(request, `projects/${project.id}/members`, { user_id: me.id, permission: "editor" });
      const context = await browser.newContext({ baseURL, storageState: await friend.storageState() });
      const theirs = await context.newPage();
      await open(theirs, project, "List");
      await theirs.getByText("Paint", { exact: true }).click();
      const note = field(theirs, "Status Note");
      await expect(note).toBeEnabled();
      await note.fill("unfinished");
      const path = `${API}/projects/${project.id}`;
      await request.delete(how === "deleted" ? path : `${path}/members/${me.id}`);
      await expect(detail(theirs)).toContainText("you no longer have access");
      await expect(theirs.getByRole("link", { name: "House" })).toHaveCount(0);
      await expect(detail(theirs)).toContainText("unfinished");
      await expect(theirs).toHaveURL(new RegExp(`/tasks/project/${project.id}$`));
      await detail(theirs).getByRole("button", { name: "Close" }).click();
      await expect(theirs).toHaveURL(/\/tasks$/);
      await context.close();
      await friend.dispose();
    });
  }

  test("project events cannot reopen a deleted task during an outage", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    const path = `${API}/${task.id}`;
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    await field(page, "Status Note").fill("unfinished");
    await request.delete(path);
    await expect(panel).toContainText("This task was deleted");
    await expect(panel).toContainText("unfinished");

    let reads = 0;
    await page.route(`**${path}`, route => {
      reads++;
      return route.fulfill({ status: 502, body: "{}" });
    });
    await request.put(`${API}/projects/${project.id}`, { data: { name: "Renamed" } });
    await expect(page.getByRole("heading", { name: "Renamed" })).toBeVisible();
    await expect(panel).toContainText("This task was deleted");
    await expect(panel.locator("input")).toHaveCount(0);
    expect(reads).toBe(0);
  });

  test("a missed deletion leaves only the local draft after a failed save", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    await page.route("**/api/events*", route => route.abort());
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    const note = field(page, "Status Note");
    await note.fill("unfinished");
    await request.delete(`${API}/${task.id}`);
    await note.blur();
    await expect(panel).toContainText("This task was deleted");
    await expect(panel).toContainText("unfinished");
    await expect(panel.getByRole("button", { name: "Retry" })).toHaveCount(0);
    await expect(panel.locator("input")).toHaveCount(0);
    await panel.getByRole("button", { name: "Discard draft" }).click();
    await expect(panel).not.toContainText("unfinished");
    await panel.getByRole("button", { name: "Close" }).click();
    await expect(panel).toHaveCount(0);
  });

  test("a save counts even when its answer gets lost", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    const path = `${API}/${task.id}`;
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const note = field(page, "Status Note");
    const alert = detail(page).locator(".alert-error");
    await expect(note).toBeEnabled();

    let offline = false;
    let reads = 0;
    await page.route(`**${path}`, async (route) => {
      if (route.request().method() === "PUT") {
        await route.fetch();
        await route.abort();
      } else if (offline) {
        reads += 1;
        await route.abort();
      } else {
        await route.continue();
      }
    });
    await note.fill("first");
    const read = page.waitForResponse((r) => r.url().endsWith(path) && r.request().method() === "GET");
    await note.blur();
    await read;
    await expect(note).toBeEnabled();
    await expect(alert).toHaveCount(0);

    offline = true;
    await note.fill("second");
    await note.blur();
    await expect(alert.filter({ hasText: "Your draft: second" })).toBeVisible();
    expect(reads).toBeGreaterThan(0);
    expect((await readTask(request, task)).status_note).toBe("second");
    offline = false;
    await request.put(path, { data: { priority: "high" } });
    await expect(field(page, "Priority")).toHaveValue("high");
    await expect(alert).toHaveCount(0);
    await expect(note).toHaveValue("second");
  });

  test("title and description are ready for typing every time", async ({ page, request }) => {
    const project = await newProject(request);
    await newTask(request, project, "Paint", { description: "Front door" });
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const panel = detail(page);
    for (let round = 0; round < 2; round++) {
      await panel.getByRole("heading", { name: "Paint" }).click();
      await expect(panel.locator("input").first()).toBeFocused();
      await page.keyboard.press("Escape");
      await panel.getByText("Front door").click();
      await expect(panel.locator("textarea").first()).toBeFocused();
      await page.keyboard.press("Escape");
    }
  });

  test("losing the permission to edit shows the saved text", async ({ browser, request, baseURL }) => {
    const friend = await signInFriend(request, baseURL!);
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    await request.put(`${API}/${task.id}`, { data: { status_note: "old" } });
    const me = await (await friend.get("/api/auth/me")).json();
    await create(request, `projects/${project.id}/members`, { user_id: me.id, permission: "editor" });
    const context = await browser.newContext({ baseURL, storageState: await friend.storageState() });
    const theirs = await context.newPage();
    await open(theirs, project, "List");
    await theirs.getByText("Paint", { exact: true }).click();
    const note = field(theirs, "Status Note");
    await expect(note).toBeEnabled();
    await note.fill("typed");

    const member = `${API}/projects/${project.id}/members/${me.id}`;
    await request.put(member, { data: { permission: "viewer" } });
    await expect(note).toBeDisabled();
    await expect(note).toHaveValue("old");
    await expect(detail(theirs).locator(".alert-error")).toContainText("Your draft: typed");
    const retry = detail(theirs).getByRole("button", { name: "Retry" });
    await expect(retry).toHaveCount(0);

    await request.put(member, { data: { permission: "editor" } });
    await retry.click();
    await expect.poll(async () => (await readTask(request, task)).status_note).toBe("typed");
    await expect(detail(theirs).locator(".alert-error")).toHaveCount(0);

    // Discarding a local edit remains possible without server write access.
    for (const kind of ["note", "description"]) {
      if (kind === "note") {
        await note.fill("discard me");
      } else {
        await detail(theirs).getByText("Add a description...").click();
        await detail(theirs).locator("textarea").first().fill("discard me");
      }
      await request.put(member, { data: { permission: "viewer" } });
      await expect(note).toBeDisabled();
      await expect(detail(theirs).locator(".alert-error")).toContainText("Your draft: discard me");
      await detail(theirs).getByRole("button", { name: "Discard draft" }).click();
      await expect(detail(theirs).locator(".alert-error")).toHaveCount(0);
      await request.put(member, { data: { permission: "editor" } });
      await expect(note).toBeEnabled();
    }
    await expect(note).toHaveValue("typed");
    await expect(detail(theirs).getByText("Add a description...")).toBeVisible();
    await context.close();
    await friend.dispose();
  });

  test("without live updates responses refresh untouched fields and stale writes conflict", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint");
    const path = `${API}/${task.id}`;
    await request.put(path, { data: { status_note: "old" } });
    await page.route("**/api/events*", route => route.abort());
    await open(page, project, "List");
    await page.getByText("Paint", { exact: true }).click();
    const note = field(page, "Status Note");
    await expect(note).toHaveValue("old");
    await request.put(path, { data: { status_note: "remote" } });
    await field(page, "Priority").selectOption("high");
    await expect(note).toHaveValue("remote");
    await note.focus();
    await note.blur();
    expect((await readTask(request, task)).status_note).toBe("remote");

    await note.fill("mine");
    await request.put(path, { data: { status_note: "newer" } });
    const result = page.waitForResponse(r => r.url().endsWith(path) && r.request().method() === "PUT");
    await note.blur();
    expect((await result).status()).toBe(409);
    await expect(detail(page).locator(".alert-error")).toContainText("newer");
    await detail(page).getByRole("button", { name: "Discard draft" }).click();
    await expect(note).toHaveValue("newer");
    expect((await readTask(request, task)).status_note).toBe("newer");
  });

  for (const view of ["List", "Board"] as const) {
    test(`${view} clear keeps tasks reopened while confirming`, async ({ page, request }) => {
      const project = await newProject(request);
      const task = await newTask(request, project, "Order paint", { status: "done" });
      await open(page, project, view);
      const clear = page.getByTitle(view === "List" ? "Delete the done tasks" : "Delete the tasks in this column");
      await clear.click();
      await expect(dialog(page)).toContainText("1 task with");
      await request.put(`${API}/${task.id}/status`, { data: { status: "todo" } });
      await expect(clear).toHaveCount(0);
      const deletion = page.waitForResponse(r => r.request().method() === "DELETE" && r.url().includes(task.id));
      await dialog(page).getByRole("button", { name: "Delete" }).click();
      expect((await deletion).status()).toBe(409);
      expect((await readTask(request, task)).status).toBe("todo");
    });
  }

  test("a title being edited survives a change from elsewhere", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Paint the door");
    await open(page, project, "List");
    await page.getByText("Paint the door").click();
    await detail(page).getByRole("heading", { name: "Paint the door" }).click();
    await detail(page).locator("input").first().fill("Paint the front door");
    await request.put(`${API}/${task.id}`, { data: { priority: "high" } });
    await expect(field(page, "Priority")).toHaveValue("high");
    await expect(detail(page).locator("input").first()).toHaveValue("Paint the front door");
    await detail(page).locator("input").first().press("Enter");
    await expect.poll(async () => (await readTask(request, task)).title).toBe("Paint the front door");
  });

  test("a repeat rule can be set and removed", async ({ page, request }) => {
    const project = await newProject(request);
    const task = await newTask(request, project, "Water plants", { due_date: "2031-05-06" });
    await open(page, project, "List");
    await page.getByText("Water plants").click();

    await field(page, "Repeat").click();
    await field(page, "Repeat").selectOption("yearly");
    await field(page, "Repeat").locator("xpath=following::select[1]").selectOption("2");
    await detail(page).locator("input[type=number]").fill("31");
    await detail(page).locator("input[type=number]").blur();
    await detail(page).getByRole("button", { name: "Save" }).click();
    await expect(detail(page).locator(".alert-error")).toContainText("Invalid repeat rule");
    expect((await readTask(request, task)).recurrence_rule).toBeFalsy();

    await field(page, "Repeat").click();
    await field(page, "Repeat").selectOption("daily");
    await detail(page).getByRole("button", { name: "Save" }).click();
    await expect.poll(async () => !!(await readTask(request, task)).recurrence_rule).toBe(true);
    await expect(detail(page).locator(".alert-error")).toHaveCount(0);

    await field(page, "Repeat").click();
    await field(page, "Repeat").selectOption("none");
    await detail(page).getByRole("button", { name: "Save" }).click();
    await expect.poll(async () => !!(await readTask(request, task)).recurrence_rule).toBe(false);
  });

  test("clearing done tasks asks first and respects the label filter", async ({ page, request }) => {
    const project = await newProject(request);
    await create(request, `projects/${project.id}/labels`, { name: "garden", color: "#22C55E" });
    for (const [title, labels] of [["Mow", ["garden"]], ["Vacuum", []]] as const) {
      const task = await newTask(request, project, title, { labels });
      await request.put(`${API}/${task.id}/status`, { data: { status: "done" } });
    }
    await open(page, project, "List");
    await page.getByRole("button", { name: "Labels" }).click();
    await page.getByRole("button", { name: "garden" }).click();
    await page.getByRole("button", { name: "Labels" }).click();
    await expect(page.getByText("Vacuum")).toHaveCount(0);
    await page.getByTitle("Delete the done tasks").click();
    await expect(dialog(page)).toContainText("1 task with");
    await dialog(page).getByRole("button", { name: "Cancel" }).click();
    await expect(page.getByText("Mow")).toBeVisible();
    await page.getByTitle("Delete the done tasks").click();
    await dialog(page).getByRole("button", { name: "Delete" }).click();
    await expect(page.getByText("Mow")).toHaveCount(0);
    const left = await (await request.get(`${API}/projects/${project.id}/tasks`)).json();
    expect(left.map((t: any) => t.title)).toEqual(["Vacuum"]);
  });

  test("a task dropped on another column lands where it was dropped", async ({ page, request }) => {
    const project = await newProject(request);
    const moved = await newTask(request, project, "Moved");
    for (const title of ["First", "Second"]) {
      const task = await newTask(request, project, title);
      await request.put(`${API}/${task.id}/status`, { data: { status: "in_progress" } });
    }
    await open(page, project, "Board");
    const column = page.locator('[data-column-status="in_progress"]');
    await expect(column.getByText("Second")).toBeVisible();
    const grip = await page.locator("[data-task-id]").filter({ hasText: "Moved" }).locator(".cursor-grab").boundingBox();
    const second = await column.locator("[data-task-id]").filter({ hasText: "Second" }).boundingBox();
    await drag(
      page,
      { x: grip!.x + grip!.width / 2, y: grip!.y + grip!.height / 2 },
      { x: second!.x + second!.width / 2, y: second!.y + 4 },
    );
    await expect.poll(async () => (await readTask(request, moved)).status).toBe("in_progress");
    await expect
      .poll(async () => {
        const all = await (await request.get(`${API}/projects/${project.id}/tasks`)).json();
        return all.map((t: any) => t.title);
      })
      .toEqual(["First", "Moved", "Second"]);
    await page.reload();
    await expect(column.locator("[data-task-id]")).toHaveText([/First/, /Moved/, /Second/]);
  });

  test("a task can be dragged out of its section, subtasks stay visible", async ({ page, request }) => {
    const project = await newProject(request);
    const section = await create(request, `projects/${project.id}/sections`, { name: "Kitchen" });
    const task = await newTask(request, project, "Fix tap", { section_id: section.id });
    await create(request, `${task.id}/subtasks`, { title: "Buy seal" });
    await newTask(request, project, "Loose end");
    await open(page, project, "List");
    const target = page.locator('[data-section-id="__unsectioned__"]');
    await expect(target.getByText("Loose end")).toBeVisible();
    const grip = await page.locator("[data-task-id]").filter({ hasText: "Fix tap" }).first().locator(".cursor-grab").first().boundingBox();
    const box = await target.locator("[data-task-id]").first().boundingBox();
    await drag(
      page,
      { x: grip!.x + grip!.width / 2, y: grip!.y + grip!.height / 2 },
      { x: box!.x + box!.width / 2, y: box!.y + 4 },
    );
    await expect.poll(async () => (await readTask(request, task)).section_id ?? null).toBeNull();
    await expect(target.getByText("Fix tap")).toBeVisible();
    await expect(target.getByText("0/1")).toBeVisible();
  });

  test("a member sees changes live and a viewer cannot edit", async ({ browser, page, request, baseURL }) => {
    const friend = await signInFriend(request, baseURL!);
    const project = await newProject(request);
    await create(request, `projects/${project.id}/sections`, { name: "Kitchen" });
    await newTask(request, project, "Shared task");

    const context = await browser.newContext({ baseURL, storageState: await friend.storageState() });
    const theirs = await context.newPage();
    await theirs.goto("/tasks");
    await expect(theirs.getByRole("link", { name: "Schedule" })).toBeVisible();
    await expect(theirs.getByRole("link", { name: "House" })).toHaveCount(0);
    const me = await (await friend.get("/api/auth/me")).json();
    const added = await request.post(`${API}/projects/${project.id}/members`, {
      data: { user_id: me.id, permission: "viewer" },
    });
    expect(added.ok(), await added.text()).toBeTruthy();
    await theirs.getByRole("link", { name: "House" }).click();
    await expect(theirs.getByText("View only")).toBeVisible();
    await expect(theirs.getByText("+ Add task")).toHaveCount(0);
    await request.put(`${API}/projects/${project.id}`, { data: { name: "Flat" } });
    await expect(theirs.getByRole("heading", { name: "Flat" })).toBeVisible();

    await theirs.getByText("Shared task").click();
    const note = field(theirs, "Status Note");
    await expect(note).toBeDisabled();
    const member = `${API}/projects/${project.id}/members/${me.id}`;
    await request.put(member, { data: { permission: "editor" } });
    await expect(note).toBeEnabled();
    await request.put(member, { data: { permission: "viewer" } });
    await expect(note).toBeDisabled();

    await request.delete(`${API}/projects/${project.id}/members/${me.id}`);
    await expect(theirs).toHaveURL(/\/tasks$/);
    await context.close();
    await friend.dispose();
  });
});
