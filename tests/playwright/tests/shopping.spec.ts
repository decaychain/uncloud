import { test, expect, Page, APIRequestContext } from "@playwright/test";
import { FRIEND, signInFriend } from "../helpers/friend";

const API = "/api/shopping";

async function removeAll(request: APIRequestContext) {
  for (const path of ["lists", "items", "categories", "shops"]) {
    for (const entry of await (await request.get(`${API}/${path}`)).json()) {
      if (!entry.shared_by) await request.delete(`${API}/${path}/${entry.id}`);
    }
  }
}

async function create(request: APIRequestContext, path: string, data: object): Promise<any> {
  const response = await request.post(`${API}/${path}`, { data });
  expect(response.ok(), await response.text()).toBeTruthy();
  return response.json();
}

const newItem = (request: APIRequestContext, list: any, name: string) =>
  create(request, `lists/${list.id}/items`, {
    name,
    categories: [],
    shop_ids: [],
    recurring: false,
  });

const itemsOf = async (request: APIRequestContext, list: any): Promise<any[]> =>
  (await (await request.get(`${API}/lists/${list.id}/items`)).json()).items;

const row = (page: Page, name: string) =>
  page.locator("div.group").filter({ has: page.locator("input[type=checkbox]") }).filter({ hasText: name });

const dialog = (page: Page) => page.locator(".modal.modal-open");

async function menu(page: Page, name: string, action: string) {
  await row(page, name).hover();
  await row(page, name).getByRole("button", { name: "..." }).click();
  await row(page, name).getByText(action, { exact: true }).click();
}

test.describe("Shopping", () => {
  test.beforeEach(async ({ request }) => removeAll(request));
  test.afterAll(async ({ request }) => removeAll(request));

  test("the quantity typed in the editor is saved", async ({ page, request }) => {
    const list = await create(request, "lists", { name: "Weekly" });
    await newItem(request, list, "Milk");
    await page.goto("/shopping");
    await row(page, "Milk").getByText("Milk").click();
    await page.getByPlaceholder("e.g. 2x, 500g").fill("2 l");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(row(page, "Milk")).toContainText("2 l");
    expect((await itemsOf(request, list))[0].quantity).toBe("2 l");
  });

  test("renaming an item preserves a quantity updated elsewhere", async ({ page, request }) => {
    const list = await create(request, "lists", { name: "Weekly" });
    const milk = await newItem(request, list, "Milk");
    await page.goto("/shopping");
    await row(page, "Milk").getByText("Milk").click();
    await page.locator("fieldset input").first().fill("Oat milk");
    await request.patch(`${API}/lists/${list.id}/items/${milk.id}`, { data: { quantity: "3 bags" } });
    await expect(row(page, "Milk")).toContainText("3 bags");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByPlaceholder("e.g. 2x, 500g")).toHaveCount(0);
    await expect(row(page, "Oat milk")).toContainText("3 bags");
    expect((await itemsOf(request, list))[0].quantity).toBe("3 bags");
  });

  test("items brought to the top are in order of the last move", async ({ page, request }) => {
    const list = await create(request, "lists", { name: "Weekly" });
    for (const name of ["Apples", "Bread", "Cheese"]) await newItem(request, list, name);
    await page.goto("/shopping");
    await menu(page, "Bread", "Bring to top");
    await expect(page.locator("div.group input[type=checkbox] ~ span.flex-1").first()).toHaveText("Bread");
    await menu(page, "Cheese", "Bring to top");
    await expect(page.locator("div.group input[type=checkbox] ~ span.flex-1")).toHaveText(["Cheese", "Bread", "Apples"]);
  });

  test("deleting a category asks first", async ({ page, request }) => {
    await create(request, "categories", { name: "Cosmetics" });
    await create(request, "lists", { name: "Weekly" });
    await page.goto("/shopping");
    await page.getByTitle("Settings", { exact: true }).click();
    await dialog(page).getByTitle("Delete category").last().click();
    const question = dialog(page).filter({ hasText: "Delete category?" }).last();
    await expect(question).toContainText("Cosmetics");
    await question.getByRole("button", { name: "Delete", exact: true }).click();
    await expect(dialog(page).getByText("Cosmetics")).toHaveCount(0);
  });

  test("a shared list updates live and can be left", async ({ page, request, baseURL }) => {
    const friend = await signInFriend(request, baseURL!);
    await removeAll(friend);
    const list = await create(friend, "lists", { name: "Party" });
    await page.goto("/shopping");
    await expect(page.getByText("Party")).toHaveCount(0);

    await friend.post(`${API}/lists/${list.id}/share`, { data: { username: "e2euser" } });
    await expect(page.getByText(`(shared by ${FRIEND})`)).toBeVisible();
    await newItem(friend, list, "Crisps");
    await expect(row(page, "Crisps")).toBeVisible();
    await row(page, "Crisps").getByText("Crisps").click();
    await expect(page.getByText(`${FRIEND} added this item.`)).toBeVisible();
    await expect(page.locator("fieldset input").first()).toBeDisabled();
    await page.getByPlaceholder("e.g. 2x, 500g").fill("3 bags");
    await page.getByRole("button", { name: "Save" }).click();
    await expect.poll(async () => (await itemsOf(friend, list))[0].quantity).toBe("3 bags");

    const entry = page.locator("div.group").filter({ hasText: "shared by" });
    await entry.hover();
    await entry.getByRole("button", { name: "..." }).click();
    await expect(entry.getByText("Rename")).toHaveCount(0);
    await entry.getByText("Leave list").click();
    await dialog(page).getByRole("button", { name: "Leave" }).click();
    await expect(page.getByText(`(shared by ${FRIEND})`)).toHaveCount(0);
    await removeAll(friend);
    await friend.dispose();
  });
});
