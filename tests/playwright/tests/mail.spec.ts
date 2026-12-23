import { test, expect, Page, APIRequestContext } from "@playwright/test";
import { randomUUID } from "crypto";
import { connect } from "net";
import { createInterface } from "readline";

// Needs a GreenMail server, see TESTING.md.
const HOST = process.env.MAIL_HOST || "127.0.0.1";
const IMAP_PORT = Number(process.env.MAIL_IMAP_PORT || 0);
const SMTP_PORT = Number(process.env.MAIL_SMTP_PORT || 0);

test.skip(!IMAP_PORT || !SMTP_PORT, "MAIL_IMAP_PORT and MAIL_SMTP_PORT not set");

/** Sends each step and waits for a reply line that matches. */
async function talk(port: number, steps: [string, RegExp][]): Promise<string> {
  const socket = connect(port, HOST);
  const lines = createInterface({ input: socket })[Symbol.asyncIterator]();
  let transcript = "";
  try {
    for (const [send, done] of steps) {
      if (send) socket.write(send + "\r\n");
      for (;;) {
        const { value, done: closed } = await lines.next();
        if (closed) throw new Error(`Mail server hung up:\n${transcript}`);
        transcript += value + "\n";
        if (done.test(value)) break;
      }
    }
  } finally {
    socket.destroy();
  }
  return transcript;
}

async function deliver(to: string, headers: string[], body: string) {
  await talk(SMTP_PORT, [
    ["", /^220 /],
    ["HELO test", /^250 /],
    ["MAIL FROM:<sender@example.org>", /^250/],
    [`RCPT TO:<${to}>`, /^250/],
    ["DATA", /^354/],
    [[...headers, "", body, "."].join("\r\n"), /^250/],
  ]);
}

/** GreenMail creates a mailbox with its first message; the password is the address. */
async function imap(user: string, commands: string[]): Promise<string> {
  return talk(IMAP_PORT, [
    ["", /^\* OK/],
    [`a LOGIN "${user}" "${user}"`, /^a OK/],
    ...commands.map((c, i): [string, RegExp] => [`b${i} ${c}`, new RegExp(`^b${i} OK`)]),
  ]);
}

const PIXEL =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

function richMessage(user: string): [string[], string] {
  return [
    [
      'From: "Doe, Jane" <jane@example.org>',
      "Reply-To: team@example.org",
      `To: ${user}, bob@example.org`,
      "Subject: Plans for Monday",
      "Message-ID: <plans@example.org>",
      "MIME-Version: 1.0",
      'Content-Type: multipart/mixed; boundary="mix"',
    ],
    [
      "--mix",
      'Content-Type: multipart/related; boundary="rel"',
      "",
      "--rel",
      "Content-Type: text/html; charset=utf-8",
      "",
      '<p>See <a href="https://example.org/plan">the plan</a>. In code: data-uc-remote-src= stays.</p>',
      '<img alt="inline" src="cid:pic"><img alt="remote" src="https://img.example.org/x.png">',
      "--rel",
      "Content-Type: image/png",
      "Content-ID: <pic>",
      "Content-Transfer-Encoding: base64",
      "",
      PIXEL,
      "--rel--",
      "--mix",
      'Content-Type: text/plain; name="notes.txt"',
      'Content-Disposition: attachment; filename="notes.txt"',
      "",
      "remember the milk",
      "--mix--",
    ].join("\r\n"),
  ];
}

async function newMailbox(): Promise<string> {
  const user = `u${randomUUID().slice(0, 8)}@example.org`;
  await deliver(user, ...richMessage(user));
  await imap(user, ["CREATE Sent", "CREATE Archive", "CREATE Trash"]);
  return user;
}

async function removeAccounts(request: APIRequestContext) {
  for (const account of await (await request.get("/api/mail/accounts")).json()) {
    await request.delete(`/api/mail/accounts/${account.id}`);
  }
}

async function addAccount(page: Page, user: string, password = user) {
  await page.goto("/mail");
  await page.getByRole("button", { name: "Add account" }).first().click();
  const dialog = page.locator(".modal.modal-open");
  await dialog.getByLabel("Display name").fill("Test Person");
  await dialog.getByLabel("Email address").fill(user);
  for (const [kind, port] of [["IMAP", IMAP_PORT], ["SMTP", SMTP_PORT]] as const) {
    await dialog.getByLabel(`${kind} host`).fill(HOST);
    await dialog.getByLabel(`${kind} security`).selectOption("plain");
    await dialog
      .getByLabel("Port")
      .nth(kind === "IMAP" ? 0 : 1)
      .fill(String(port));
  }
  await dialog.getByLabel("App password").fill(password);
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(dialog).toBeHidden({ timeout: 20000 });
}

async function openInbox(page: Page) {
  await page.getByRole("button", { name: /INBOX/i }).first().click();
}

async function openRichMessage(page: Page) {
  await openInbox(page);
  await page.getByRole("button", { name: /Plans for Monday/ }).first().click();
  await expect(page.getByText("From: Doe, Jane <jane@example.org>")).toBeVisible({
    timeout: 20000,
  });
}

function editor(page: Page) {
  return page.locator("#mail-compose-editor .tiptap");
}

function drafts(page: Page) {
  return page.locator("section").filter({ hasText: "Local drafts" });
}

test.describe("Mail", () => {
  test.beforeEach(async ({ request }) => removeAccounts(request));
  test.afterAll(async ({ request }) => removeAccounts(request));

  test("shows a message with safe links, pictures and attachments", async ({ page }) => {
    await page.route("https://img.example.org/**", (route) => route.abort());
    await addAccount(page, await newMailbox());
    await openRichMessage(page);

    const link = page.getByRole("link", { name: "the plan" });
    await expect(link).toHaveAttribute("target", "_blank");
    await expect(link).toHaveAttribute("rel", /noopener/);
    const inline = page.getByAltText("inline");
    await expect
      .poll(() => inline.evaluate((img: HTMLImageElement) => img.naturalWidth))
      .toBe(1);

    await expect(page.getByAltText("remote")).not.toHaveAttribute("src", /.+/);
    await page.getByRole("button", { name: "Load images" }).click();
    await expect(page.getByAltText("remote")).toHaveAttribute(
      "src",
      "https://img.example.org/x.png"
    );
    await expect(page.getByText("data-uc-remote-src= stays")).toBeVisible();

    const popup = page.waitForEvent("popup");
    await page.getByRole("button", { name: "Open notes.txt" }).click();
    expect((await popup).url()).toMatch(/\/mail\/attachments\/.+\/open|about:blank/);
  });

  test("answers go to Reply-To and are sent with the signature", async ({ page }) => {
    const user = await newMailbox();
    const other = await newMailbox();
    await addAccount(page, user);

    await page.getByTitle("Account settings").click();
    const settings = page.locator(".modal.modal-open");
    await settings.getByTitle("Edit identity").click();
    await settings.getByLabel("Signature").fill("Kind regards\nTest <Person>");
    await settings.getByRole("button", { name: "Save identity" }).click();
    await expect(page.getByText("Identity saved")).toBeVisible();
    await settings.getByRole("button", { name: "Cancel", exact: true }).last().click();

    await openRichMessage(page);
    await page.getByTitle("Reply all").click();
    await expect(page.getByLabel("To", { exact: true })).toHaveValue("team@example.org");
    await expect(page.getByLabel("Cc", { exact: true })).toHaveValue("bob@example.org");
    await expect(editor(page)).toContainText("Test <Person>");
    await expect(editor(page)).toContainText("Doe, Jane <jane@example.org> wrote:");

    await page.getByTitle("Reply", { exact: true }).waitFor({ state: "hidden" });
    await page.getByLabel("To", { exact: true }).fill(`"Roe, Ann" <${other}>, joh`);
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText('"joh" is not a complete email address.')).toBeVisible();
    await page.getByLabel("To", { exact: true }).fill(`"Roe, Ann" <${other}>`);
    await page.getByLabel("Cc", { exact: true }).fill("");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(/^Message sent/)).toBeVisible({ timeout: 20000 });
    await expect(drafts(page)).toBeHidden();

    const received = await imap(other, ["SELECT INBOX", "FETCH 2 BODY[]"]);
    expect(received).toContain("Re: Plans for Monday");
    expect(received).toContain("In-Reply-To: <plans@example.org>");
    const name = Buffer.from("Roe, Ann").toString("base64");
    expect(received).toContain(`=?utf-8?b?${name}?= <${other}>`);
    expect(received).toContain("Kind regards");
  });

  test("a forward takes the attachments along", async ({ page }) => {
    const user = await newMailbox();
    const other = await newMailbox();
    await addAccount(page, user);
    await openRichMessage(page);
    await page.getByTitle("Forward").click();
    await expect(page.getByRole("button", { name: "Remove notes.txt" })).toBeVisible();
    await page.getByLabel("To", { exact: true }).fill(other);
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(/^Message sent/)).toBeVisible({ timeout: 20000 });
    const received = await imap(other, ["SELECT INBOX", "FETCH 2 BODY[]"]);
    expect(received).toContain("Fwd: Plans for Monday");
    expect(received).toContain("notes.txt");
  });

  test("closing right after typing keeps the draft", async ({ page }) => {
    await addAccount(page, await newMailbox());
    await page.getByRole("button", { name: "Compose" }).click();
    await page.getByLabel("Subject").fill("Half an idea");
    await editor(page).click();
    await page.keyboard.type("first words");
    await page.getByRole("button", { name: "Close", exact: true }).click();
    await drafts(page).getByText("Half an idea").click();
    await expect(editor(page)).toContainText("first words");

    // Leaving the page at once must not lose the edit either.
    await page.getByLabel("Subject").fill("A whole idea");
    await page.getByRole("link", { name: "Files" }).first().click();
    await expect(page).not.toHaveURL(/mail/);
    await page.goto("/mail");
    await expect(drafts(page).getByText("A whole idea")).toBeVisible();
    await expect(drafts(page).getByText("Half an idea")).toBeHidden();

    // Another draft must not take over the text of the first one.
    await page.getByRole("button", { name: "Compose" }).click();
    await page.getByLabel("Subject").fill("Second");
    await drafts(page).getByText("A whole idea").click();
    await expect(page.getByLabel("Subject")).toHaveValue("A whole idea");
    await expect(editor(page)).toContainText("first words");
    await expect(drafts(page).getByText("Second")).toBeVisible();

    await page.getByRole("button", { name: "Discard" }).click();
    const confirm = page.locator(".modal.modal-open");
    await confirm.getByRole("button", { name: "Discard" }).click();
    await expect(drafts(page).getByText("A whole idea")).toBeHidden();
    await page.getByRole("button", { name: "Delete draft Second" }).click();
    await confirm.getByRole("button", { name: "Delete" }).click();
    await expect(drafts(page)).toBeHidden();
  });

  test("a failed send keeps the message", async ({ page }) => {
    await addAccount(page, await newMailbox());
    await page.route("**/mail/accounts/*/send", (route) =>
      route.fulfill({ status: 502, json: { error: "The mail server said no." } })
    );
    await page.getByRole("button", { name: "Compose" }).click();
    await page.getByLabel("To", { exact: true }).fill("someone@example.org");
    await page.getByLabel("Subject").fill("Important");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(/The message was not sent\. .*said no/)).toBeVisible();
    await expect(page.getByLabel("Subject")).toHaveValue("Important");
    await page.getByRole("button", { name: "Close", exact: true }).click();
    await expect(drafts(page).getByText("Important")).toBeVisible();
  });

  test("reading, bulk actions and moving update the folder", async ({ page }) => {
    const user = await newMailbox();
    for (let i = 1; i <= 3; i++) {
      await deliver(user, ["From: a@example.org", `Subject: Note ${i}`], "text");
    }
    await addAccount(page, user);
    await openInbox(page);
    const row = (name: string) => page.getByRole("button", { name: new RegExp(name) });
    await expect(row("Note 3")).toBeVisible({ timeout: 20000 });

    await page.getByRole("button", { name: "Select", exact: true }).click();
    await row("Note 1").click();
    await row("Note 2").click();
    await expect(page.getByText("2 selected")).toBeVisible();
    await page.getByRole("button", { name: "Read", exact: true }).click();
    await expect(page.getByText("Marked 2 messages as read")).toBeVisible();
    await page.getByRole("button", { name: "Archive", exact: true }).click();
    await expect(page.getByText("Archived 2 messages")).toBeVisible();
    await expect(row("Note 1")).toBeHidden();
    await page.getByRole("button", { name: "Done" }).click();

    await row("Note 3").click();
    await page.getByLabel("Move to folder").selectOption({ label: "Trash" });
    await page.getByTitle("Move", { exact: true }).click();
    await expect(page.getByText("Message moved to Trash")).toBeVisible();
    await expect(row("Note 3")).toBeHidden();
    await expect(page.getByText("Select a message")).toBeVisible();
  });

  test("a wrong port is refused and a wrong password is reported", async ({ page }) => {
    const user = await newMailbox();
    await page.goto("/mail");
    await page.getByRole("button", { name: "Add account" }).first().click();
    const dialog = page.locator(".modal.modal-open");
    await dialog.getByLabel("Email address").fill(user);
    await dialog.getByLabel("Port").first().fill("99999");
    await dialog.getByRole("button", { name: "Create", exact: true }).click();
    await expect(page.getByText("The IMAP port must be a number")).toBeVisible();
    await expect(dialog.getByLabel("Email address")).toHaveValue(user);

    await addAccount(page, user, "wrong");
    await expect(page.locator(".bg-error")).toBeVisible({ timeout: 20000 });
  });

  test("works at phone size", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await addAccount(page, await newMailbox());
    await openRichMessage(page);
    const width = await page.evaluate(() => document.documentElement.scrollWidth);
    expect(width).toBeLessThanOrEqual(390);
    await page.getByRole("button", { name: "Messages" }).click();
    await page.getByRole("button", { name: "Folders" }).click();
    await page.getByRole("button", { name: "Compose" }).click();
    await expect(page.getByRole("button", { name: "Send" })).toBeInViewport();
  });
});
