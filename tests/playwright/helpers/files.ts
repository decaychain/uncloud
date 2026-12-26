import { expect } from "@playwright/test";
import type { APIRequestContext, Page } from "@playwright/test";
import { deflateSync } from "zlib";

type Item = { id: string; name: string };

export async function upload(
  request: APIRequestContext,
  name: string,
  buffer: Buffer | string,
  options: { mimeType?: string; parentId?: string } = {},
): Promise<Item> {
  const multipart: Record<string, any> = {
    file: {
      name,
      mimeType: options.mimeType ?? "text/plain",
      buffer: Buffer.from(buffer as any),
    },
  };
  if (options.parentId) multipart.parent_id = options.parentId;
  const response = await request.post("/api/uploads/simple", { multipart });
  expect(response.ok(), `Upload of ${name} should succeed`).toBeTruthy();
  return response.json();
}

export async function createFolder(
  request: APIRequestContext,
  name: string,
  parentId?: string,
): Promise<Item> {
  const response = await request.post("/api/folders", {
    data: { name, ...(parentId ? { parent_id: parentId } : {}) },
  });
  expect(response.ok(), `Creating ${name} should succeed`).toBeTruthy();
  return response.json();
}

export function item(page: Page, id: string) {
  return page.locator(`[id="file-${id}"]`);
}

/** Open the menu of an item with the right mouse button. */
export async function openMenu(page: Page, id: string) {
  await item(page, id).click({ button: "right" });
  const menu = page.getByRole("menu");
  await expect(menu).toBeVisible();
  return menu;
}

function chunk(type: string, data: Buffer): Buffer {
  const body = Buffer.concat([Buffer.from(type), data]);
  let crc = 0xffffffff;
  for (const byte of body) {
    crc ^= byte;
    for (let i = 0; i < 8; i++) crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
  }
  const out = Buffer.alloc(body.length + 8);
  out.writeUInt32BE(data.length, 0);
  body.copy(out, 4);
  out.writeUInt32BE((crc ^ 0xffffffff) >>> 0, body.length + 4);
  return out;
}

/** A small image of one colour. */
export function png(red: number, green: number, blue: number): Buffer {
  const size = 32;
  const header = Buffer.alloc(13);
  header.writeUInt32BE(size, 0);
  header.writeUInt32BE(size, 4);
  header.set([8, 2, 0, 0, 0], 8);
  const row = Buffer.concat([
    Buffer.from([0]),
    ...Array.from({ length: size }, () => Buffer.from([red, green, blue])),
  ]);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(Buffer.concat(Array(size).fill(row)))),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

/** Silence, `seconds` long. */
export function wav(seconds: number): Buffer {
  const rate = 8000;
  const samples = Buffer.alloc(rate * seconds, 128);
  const header = Buffer.alloc(44);
  header.write("RIFF", 0);
  header.writeUInt32LE(36 + samples.length, 4);
  header.write("WAVEfmt ", 8);
  header.writeUInt32LE(16, 16);
  header.writeUInt16LE(1, 20);
  header.writeUInt16LE(1, 22);
  header.writeUInt32LE(rate, 24);
  header.writeUInt32LE(rate, 28);
  header.writeUInt16LE(1, 32);
  header.writeUInt16LE(8, 34);
  header.write("data", 36);
  header.writeUInt32LE(samples.length, 40);
  return Buffer.concat([header, samples]);
}
