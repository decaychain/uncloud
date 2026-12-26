import { APIRequestContext, Browser, expect, Page, request } from "@playwright/test";

export const FRIEND = "e2efriend";
const PASSWORD = "TestPassword123!";

/** A second user with their own session. Dispose of it after use. */
export async function signInFriend(admin: APIRequestContext, baseURL: string): Promise<APIRequestContext> {
  const created = await admin.post("/api/admin/users", {
    data: { username: FRIEND, email: "friend@test.local", password: PASSWORD },
  });
  expect(created.ok() || created.status() === 409 || created.status() === 400).toBeTruthy();
  const friend = await request.newContext({ baseURL, storageState: { cookies: [], origins: [] } });
  const signedIn = await friend.post("/api/auth/login", { data: { username: FRIEND, password: PASSWORD } });
  expect(signedIn.ok(), await signedIn.text()).toBeTruthy();
  return friend;
}

/** A page on which the second user is signed in. Close its context after use. */
export async function openAsFriend(browser: Browser, admin: APIRequestContext, baseURL: string): Promise<Page> {
  const friend = await signInFriend(admin, baseURL);
  const context = await browser.newContext({ baseURL, storageState: await friend.storageState() });
  await friend.dispose();
  return context.newPage();
}
