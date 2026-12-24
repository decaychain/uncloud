import { test, expect, Page, Locator, APIRequestContext } from "@playwright/test";

const API = "/api/finance";

async function list(request: APIRequestContext, path: string): Promise<any[]> {
  const body = await (await request.get(`${API}/${path}`)).json();
  return Array.isArray(body) ? body : body.items;
}

async function removeAll(request: APIRequestContext) {
  for (const path of ["transactions?limit=500&include_reconciliations=true", "accounts", "categories", "rules", "settlements"]) {
    for (const item of await list(request, path)) {
      await request.delete(`${API}/${path.split("?")[0]}/${item.id}`);
    }
  }
}

async function create(request: APIRequestContext, path: string, data: object): Promise<any> {
  const response = await request.post(`${API}/${path}`, { data });
  expect(response.ok(), await response.text()).toBeTruthy();
  return response.json();
}

const newAccount = (request: APIRequestContext, name = "Giro", more: object = {}) =>
  create(request, "accounts", {
    name,
    account_type: "checking",
    currency: "EUR",
    opening_balance_minor: 0,
    ...more,
  });

const newTransaction = (request: APIRequestContext, account: any, more: object = {}) =>
  create(request, "transactions", {
    account_id: account.id,
    date: today(),
    amount_minor: -1000,
    description: "Lunch",
    ...more,
  });

function today(): string {
  const now = new Date();
  const two = (n: number) => String(n).padStart(2, "0");
  return `${now.getFullYear()}-${two(now.getMonth() + 1)}-${two(now.getDate())}`;
}

const dialog = (page: Page) => page.locator(".modal.modal-open");

/** The input, select or textarea under a label. */
const field = (box: Locator, label: string) =>
  box
    .locator(".form-control")
    .filter({ has: box.page().getByText(label, { exact: true }) })
    .locator("input, select, textarea")
    .first();

const row = (page: Page, text: string) => page.getByRole("row").filter({ hasText: text });

async function menu(page: Page, text: string, action: string) {
  await row(page, text).getByLabel("Transaction menu").click();
  await row(page, text).getByText(action, { exact: true }).click();
}

test.describe("Finance", () => {
  test.beforeEach(async ({ request }) => removeAll(request));
  test.afterAll(async ({ request }) => removeAll(request));

  test("an account takes amounts in either notation and can lose its IBAN", async ({ page, request }) => {
    await page.goto("/finance/accounts");
    await page.getByRole("button", { name: "Add account" }).click();
    await field(dialog(page), "Name").fill("Savings");
    await field(dialog(page), "IBAN").fill("DE89 3704 0044 0532 0130 00");
    await field(dialog(page), "Opening balance").fill("1,234");
    await dialog(page).getByRole("button", { name: "Save" }).click();
    await expect(dialog(page)).toContainText("can be read in two ways");
    await field(dialog(page), "Opening balance").fill("1.234,56");
    await dialog(page).getByRole("button", { name: "Save" }).click();
    await expect(row(page, "Savings")).toContainText("1234.56 EUR");

    await row(page, "Savings").getByRole("button", { name: "Edit" }).click();
    await field(dialog(page), "IBAN").fill("");
    await dialog(page).getByRole("button", { name: "Save" }).click();
    await expect(dialog(page)).toBeHidden();
    expect((await list(request, "accounts"))[0].iban).toBeNull();

    await row(page, "Savings").getByRole("button", { name: "Delete" }).click();
    await dialog(page).getByRole("button", { name: "Cancel" }).click();
    await expect(row(page, "Savings")).toBeVisible();
    await row(page, "Savings").getByRole("button", { name: "Delete" }).click();
    await dialog(page).getByRole("button", { name: "Delete" }).click();
    await expect(page.getByText("No accounts yet.")).toBeVisible();
  });

  test("a transaction can lose its category and notes", async ({ page, request }) => {
    const account = await newAccount(request);
    const parent = await create(request, "categories", { name: "Food" });
    const category = await create(request, "categories", { name: "Canteen", parent_id: parent.id });
    await newTransaction(request, account, { category_id: category.id, notes: "with Ann" });
    await page.goto("/finance");
    await expect(row(page, "Lunch")).toContainText("Food / Canteen");
    await menu(page, "Lunch", "Edit");
    await expect(field(dialog(page), "Category")).toHaveValue(category.id);
    await field(dialog(page), "Category").selectOption("");
    await field(dialog(page), "Notes").fill("");
    await dialog(page).getByRole("button", { name: "Save" }).click();
    await expect(dialog(page)).toBeHidden();
    await expect(row(page, "Lunch")).not.toContainText("Canteen");
    const [saved] = await list(request, "transactions");
    expect([saved.category_id, saved.notes]).toEqual([null, null]);
  });

  test("duplicates are found, reviewed and merged", async ({ page, request }) => {
    const account = await newAccount(request);
    const category = await create(request, "categories", { name: "Food" });
    await newTransaction(request, account, { date: "2026-05-04", description: "Rent" });
    await newTransaction(request, account, { date: "2026-05-04", description: "rent", category_id: category.id });
    await newTransaction(request, account, { date: "2026-05-04", description: "Cinema", amount_minor: -900 });
    await newTransaction(request, account, { date: "2026-05-06", description: "CARD 77 CINEMA", amount_minor: -900 });
    await page.goto("/finance");
    await page.getByRole("button", { name: "Find duplicates" }).click();

    const groups = dialog(page).getByTestId("duplicate-group");
    await expect(groups).toHaveCount(1);
    await expect(groups.getByLabel("Remove rent", { exact: true })).toBeChecked();
    // The last remaining entry cannot be removed as well.
    await expect(groups.getByLabel("Remove Rent", { exact: true })).toBeDisabled();

    await dialog(page).getByText("Also compare dates").click();
    await expect(groups).toHaveCount(2);
    const cinema = groups.filter({ hasText: "Cinema" });
    await expect(cinema.getByRole("checkbox", { checked: true })).toHaveCount(0);
    await cinema.getByLabel("Remove Cinema").check();
    await dialog(page).getByRole("button", { name: "Remove 2 entries" }).click();
    await expect(dialog(page)).toContainText("2 entries removed.");
    await expect(dialog(page)).toContainText("No duplicates found.");
    await dialog(page).getByRole("button", { name: "Close" }).click();

    await expect(page.getByText("2 of 2")).toBeVisible();
    await expect(row(page, "Rent")).toContainText("Food");
    await expect(row(page, "CARD 77 CINEMA")).toBeVisible();
  });

  test("partial duplicate removal requires a recipient and moves notes only there", async ({ page, request }) => {
    const account = await newAccount(request);
    const groceries = await newTransaction(request, account, { description: "Groceries" });
    const dinner = await newTransaction(request, account, { description: "Dinner" });
    await newTransaction(request, account, { description: "CARD Diner", notes: "Receipt 77" });
    await page.goto("/finance");
    await page.getByRole("button", { name: "Find duplicates" }).click();
    const modal = dialog(page);
    await modal.getByLabel("Remove CARD Diner").check();
    const remove = modal.getByRole("button", { name: "Remove 1 entry" });
    await expect(remove).toBeDisabled();
    await modal.getByLabel("Move details to Dinner").check();
    await expect(remove).toBeEnabled();
    await remove.click();
    await expect(modal).toContainText("1 entry removed.");
    const entries = await list(request, "transactions");
    expect(entries).toHaveLength(2);
    expect(entries.find(t => t.id === groceries.id).notes).toBeNull();
    expect(entries.find(t => t.id === dinner.id).notes).toBe("Receipt 77");
  });

  test("duplicate pages can be skipped without deleting or carrying selections", async ({ page, request }) => {
    const account = await newAccount(request);
    for (let i = 1; i <= 101; ++i) {
      await newTransaction(request, account, { amount_minor: -i, description: `Tea ${i}` });
      await newTransaction(request, account, { amount_minor: -i, description: `Coffee ${i}` });
    }
    await page.goto("/finance");
    await page.getByRole("button", { name: "Find duplicates" }).click();
    const modal = dialog(page);
    await expect(modal.getByTestId("duplicate-group")).toHaveCount(100);
    await modal.getByLabel("Remove Tea 101", { exact: true }).check();
    await modal.getByRole("button", { name: "Next" }).click();
    await expect(modal.getByTestId("duplicate-group")).toHaveCount(1);
    await expect(modal.getByLabel("Remove Tea 1", { exact: true })).toBeVisible();
    await expect(modal.getByRole("button", { name: "Remove 0 entries" })).toBeDisabled();
    await modal.getByRole("button", { name: "Previous" }).click();
    await expect(modal.getByTestId("duplicate-group")).toHaveCount(100);
    await expect(modal.getByLabel("Remove Tea 101", { exact: true })).not.toBeChecked();
  });

  test("removing on a later page stays there until it is empty", async ({ page, request }) => {
    const account = await newAccount(request);
    for (let i = 1; i <= 102; ++i) {
      await newTransaction(request, account, { amount_minor: -i, description: `Tea ${i}` });
      await newTransaction(request, account, { amount_minor: -i, description: `Coffee ${i}` });
    }
    await page.goto("/finance");
    await page.getByRole("button", { name: "Find duplicates" }).click();
    const modal = dialog(page);
    await modal.getByRole("button", { name: "Next" }).click();
    await modal.getByLabel("Remove Tea 2", { exact: true }).check();
    await modal.getByRole("button", { name: "Remove 1 entry" }).click();
    await expect(modal).toContainText("Groups 101–101 of 101");
    await modal.getByLabel("Remove Tea 1", { exact: true }).check();
    await modal.getByRole("button", { name: "Remove 1 entry" }).click();
    await expect(modal.getByTestId("duplicate-group")).toHaveCount(100);
    await expect(modal).toContainText("1 entry removed.");
  });

  test("deleting far down the list keeps the loaded rows", async ({ page, request }) => {
    const account = await newAccount(request);
    for (let i = 0; i < 60; i++) {
      const day = String((i % 28) + 1).padStart(2, "0");
      await newTransaction(request, account, {
        date: `2025-0${1 + Math.floor(i / 28)}-${day}`,
        description: `Payment ${i}.`,
      });
    }
    await page.goto("/finance");
    await expect(page.getByText("50 of 60")).toBeVisible();
    await page.getByRole("button", { name: "Load more" }).scrollIntoViewIfNeeded();
    await expect(page.getByText("60 of 60")).toBeVisible();
    await menu(page, "Payment 0.", "Delete");
    await dialog(page).getByRole("button", { name: "Delete" }).click();
    await expect(page.getByText("59 of 59")).toBeVisible();
    await expect(row(page, "Payment 1.")).toBeVisible();
  });

  test("a slow answer for an old filter does not replace the new one", async ({ page, request }) => {
    const [giro, cash] = [await newAccount(request), await newAccount(request, "Cash")];
    await newTransaction(request, giro, { description: "Rent" });
    await newTransaction(request, cash, { description: "Ice cream" });
    await page.goto("/finance");
    await expect(row(page, "Rent")).toBeVisible();
    let answered: () => void;
    const slowAnswer = new Promise<void>((resolve) => (answered = resolve));
    await page.route(`**/finance/transactions?*account_id=${giro.id}*`, async (route) => {
      const response = await route.fetch();
      await new Promise((resolve) => setTimeout(resolve, 1000));
      await route.fulfill({ response });
      answered();
    });
    const account = page.getByLabel("Account");
    await account.selectOption(giro.id);
    await account.selectOption(cash.id);
    await slowAnswer;
    await page.waitForTimeout(300);
    await expect(row(page, "Ice cream")).toBeVisible();
    await expect(row(page, "Rent")).toBeHidden();
  });

  test("totals cover all rows and keep currencies apart", async ({ page, request }) => {
    const euro = await newAccount(request);
    const dollar = await newAccount(request, "Travel", { currency: "USD" });
    for (let i = 0; i < 55; i++) await newTransaction(request, euro);
    await newTransaction(request, dollar, { amount_minor: -700, description: "Bagel" });
    await page.goto("/finance");
    await page.getByLabel("Range").selectOption("this_month");
    await expect(page.getByText("-550.00 EUR", { exact: true }).first()).toBeVisible();
    await page.getByText("Income / Expenses").click();
    await expect(page.getByText("-550.00 EUR · -7.00 USD")).toBeVisible();
    await page.getByRole("button", { name: "Show breakdown" }).click();
    await page.getByRole("button", { name: /Uncategorized.*-7.00 USD/ }).click();
    await expect(page.getByText("50 of 56")).toBeVisible();
    await expect(page.getByLabel("Range")).toHaveValue("this_month");
  });

  test("an import keeps equal rows and can be reverted", async ({ page, request }) => {
    await newAccount(request, "Cash");
    const line = (text: string, amount: string) =>
      `DE89370400440532013000;05.03.26;05.03.26;KARTE;${text};;;;;;;Shop;DE89370400440532013000;X;${amount};EUR;gebucht`;
    const header = Array.from({ length: 17 }, (_, i) => `h${i}`).join(";");
    const csv = [header, line("Ticket", "-3,20"), line("Ticket", "-3,20"), line("Odd", "x")].join("\n");
    await page.goto("/finance/imports");
    await page.getByRole("button", { name: "Import CSV" }).click();
    await expect(field(dialog(page), "Account")).toHaveValue("");
    await field(dialog(page), "CSV file").setInputFiles({
      name: "bank.csv",
      mimeType: "text/csv",
      buffer: Buffer.from(csv),
    });
    await dialog(page).getByRole("button", { name: "Import", exact: true }).click();
    await expect(dialog(page)).toContainText("Imported: 2 · Skipped (duplicates): 0 · Errors: 1");
    await expect(dialog(page)).toContainText("Auto-created account");
    await dialog(page).getByRole("button", { name: "Done" }).click();

    const run = row(page, "bank.csv").first();
    await run.getByRole("button", { name: "Revert" }).click();
    await expect(dialog(page)).toContainText('Reverting "bank.csv" deletes transactions that belong only to this import.');
    await expect(dialog(page)).toContainText("You’ll keep entries that you also added by hand or that another active import contains.");
    await dialog(page).getByRole("button", { name: "Revert" }).click();
    await expect(run).toContainText("reverted");
    expect(await list(request, "transactions")).toEqual([]);
  });

  test("a corrected sign is reported as a row conflict until the wrong import is reverted", async ({ page, request }) => {
    const account = await newAccount(request);
    const builtin = (await list(request, "import-schemas")).find(s => s.is_builtin);
    const clone = await create(request, `import-schemas/${builtin.id}/clone`, {});
    const schema = `${API}/import-schemas/${clone.id}`;
    const filename = `wrong-sign-${account.id}.csv`;
    const buffer = Buffer.from("h;;;;;;;;;;;;;;;;\nDE1;05.03.26;05.03.26;KARTE;Ticket;;;;;;;Shop;DE2;X;-9,99;EUR;gebucht\n");
    try {
      expect((await request.put(schema, { data: { ...clone, amount_sign_convention: "positive_debit" } })).ok()).toBeTruthy();
      const first = await request.post(`${API}/import`, {
        multipart: {
          account_id: account.id, schema_id: clone.id,
          csv: { name: filename, mimeType: "text/csv", buffer },
        },
      });
      expect((await first.json()).imported).toBe(1);
      const upload = async () => {
        await page.getByRole("button", { name: "Import CSV" }).click();
        await field(dialog(page), "Account").selectOption(account.id);
        await field(dialog(page), "Schema").selectOption(builtin.id);
        await field(dialog(page), "CSV file").setInputFiles({ name: "correct.csv", mimeType: "text/csv", buffer });
        await dialog(page).getByRole("button", { name: "Import", exact: true }).click();
      };
      await page.goto("/finance/imports");
      await upload();
      await expect(dialog(page)).toContainText("Import finished with row errors");
      await expect(dialog(page)).toContainText("line 2: This reference has a different date or amount");
      await dialog(page).getByRole("button", { name: "Done" }).click();
      await row(page, filename).getByRole("button", { name: "Revert" }).click();
      await dialog(page).getByRole("button", { name: "Revert" }).click();
      await expect(row(page, filename)).toContainText("reverted");
      await upload();
      await expect(dialog(page)).toContainText("Imported: 1 · Skipped (duplicates): 0 · Errors: 0");
      expect((await list(request, "transactions")).map(t => t.amount_minor)).toEqual([-999]);
    } finally {
      await request.delete(schema);
    }
  });

  test("a balance check has to be previewed again after a change", async ({ page, request }) => {
    const account = await newAccount(request);
    await newTransaction(request, account);
    await page.goto("/finance/accounts");
    await row(page, "Giro").getByRole("button", { name: "Reconcile" }).click();
    const apply = dialog(page).getByRole("button", { name: "Apply" });
    await field(dialog(page), "Statement balance").fill("5,00");
    await dialog(page).getByRole("button", { name: "Preview" }).click();
    await expect(dialog(page)).toContainText("15.00 EUR");
    await field(dialog(page), "Statement balance").fill("50,00");
    await expect(apply).toBeDisabled();
    await dialog(page).getByRole("button", { name: "Preview" }).click();
    await apply.click();
    await expect(row(page, "Giro")).toContainText("50.00 EUR");

    await row(page, "Giro").getByRole("button", { name: "Reconcile" }).click();
    await dialog(page).getByRole("button", { name: "Delete" }).click();
    await dialog(page).last().getByRole("button", { name: "Delete", exact: true }).click();
    await expect(row(page, "Giro")).toContainText("-10.00 EUR");
  });

  test("a rule is stored once even when applying it fails", async ({ page, request }) => {
    const account = await newAccount(request);
    const category = await create(request, "categories", { name: "Food" });
    await newTransaction(request, account);
    await page.goto("/finance");
    await menu(page, "Lunch", "Create rule...");
    await dialog(page).getByRole("button", { name: "Save & apply" }).click();
    await expect(dialog(page)).toContainText("Choose a category");
    await field(dialog(page), "Category").selectOption(category.id);
    await page.route("**/finance/rules/apply", (route) => route.fulfill({ status: 500, body: "" }));
    await dialog(page).getByRole("button", { name: "Save & apply" }).click();
    await expect(dialog(page)).toContainText("The rule is saved, but not applied");
    await page.unroute("**/finance/rules/apply");
    await dialog(page).getByRole("button", { name: "Save & apply" }).click();
    await expect(dialog(page)).toContainText("Updated 1 transaction(s)");
    await dialog(page).getByRole("button", { name: "Close" }).click();
    await expect(row(page, "Lunch")).toContainText("Food");
    expect(await list(request, "rules")).toHaveLength(1);
  });

  test("a category moves by form and by drag", async ({ page, request }) => {
    const home = await create(request, "categories", { name: "Home" });
    await create(request, "categories", { name: "Power" });
    await page.goto("/finance/categories");
    const parentOfPower = async () =>
      (await list(request, "categories")).find((c) => c.name === "Power").parent_id;
    const line = (name: string) =>
      page.locator(".group").filter({ has: page.getByText(name, { exact: true }) });

    await line("Power").getByRole("button", { name: "Edit" }).click();
    await field(dialog(page), "Part of").selectOption(home.id);
    await dialog(page).getByRole("button", { name: "Save" }).click();
    await expect(dialog(page)).toBeHidden();
    expect(await parentOfPower()).toBe(home.id);

    // Released outside the list: nothing moves and nothing stays grabbed.
    await line("Power").getByTitle("Drag category").hover();
    await page.mouse.down();
    await page.mouse.move(700, 700, { steps: 5 });
    await page.mouse.up();
    await expect(line("Power")).not.toHaveClass(/opacity-30/);
    expect(await parentOfPower()).toBe(home.id);

    // By touch, which used to stay bound to the grabbed row.
    const from = (await line("Power").getByTitle("Drag category").boundingBox())!;
    const to = (await page.getByText("Top level", { exact: true }).boundingBox())!;
    const touch = await page.context().newCDPSession(page);
    const point = (box: typeof from) => [{ x: box.x + box.width / 2, y: box.y + box.height / 2 }];
    await touch.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: point(from) });
    await touch.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: point(to) });
    await touch.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
    await expect.poll(parentOfPower).toBeNull();
  });

  test("deleting a settlement entry asks first", async ({ page, request }) => {
    const settlement = await create(request, "settlements", {
      counterparty: "Ben",
      direction: "owed_to_me",
      amount_minor: 5000,
      currency: "EUR",
      description: "Concert",
      opened_at: today(),
    });
    await page.goto(`/finance/settlements/${settlement.id}`);
    await page.getByRole("button", { name: "Add payment" }).click();
    await expect(field(dialog(page), "Type")).toHaveValue("payment");
    await field(dialog(page), "Amount").fill("20,5");
    await dialog(page).getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("-20.50 EUR")).toBeVisible();
    await page.getByRole("button", { name: "Delete" }).last().click();
    await dialog(page).getByRole("button", { name: "Delete" }).click();
    await expect(page.getByText("No entries yet.")).toBeVisible();
  });
});
