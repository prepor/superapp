/**
 * Binary wire codec, bounded request body reader, and cryptographic auth helpers
 * for the Superapp v2 zero-knowledge E2EE Sync Relay (`workers/sync-relay`).
 *
 * Binary format invariants MUST match `crates/sync/src/protocol.rs` byte-for-byte.
 */

export const WIRE_VERSION = 1;
export const MAX_PUSH_BODY_BYTES = 2 * 1024 * 1024; // 2 MiB aggregate binary cap
export const MAX_PULL_BODY_BYTES = 2 * 1024 * 1024; // 2 MiB aggregate pull response cap
export const MAX_BATCHES_PER_PUSH = 16;
export const MAX_BATCHES_PER_PULL = 64;
export const MAX_BATCH_PAYLOAD_BYTES = 512 * 1024; // 512 KiB per individual batch
export const MIN_BATCH_PAYLOAD_BYTES = 41; // 1B version + 24B nonce + 16B Poly1305 tag
export const MAX_KEYCHECK_BYTES = 512;

export const ACCOUNT_ID_RE = /^[0-9a-f]{32}$/;
export const DEVICE_ID_RE = /^[0-9a-f]{32}$/;
export const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

export interface PushBatchFrame {
  batchId: string;
  payload: Uint8Array;
}

export interface DecodedPushFrame {
  deviceId: string;
  batches: PushBatchFrame[];
}

export interface PullResponseHeader {
  next_cursor: number;
  next_batch_id: string;
  head_seq: number;
  has_more: boolean;
  min_retained_seq: number;
  approx_storage_bytes: number;
  high_water: boolean;
  batch_count: number;
}

export interface PullBatchRow {
  serverSeq: number;
  batchId: string;
  origin: string;
  payload: Uint8Array;
}

export function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "content-type": "application/json; charset=utf-8",
      "cache-control": "no-store",
    },
  });
}

export async function sha256Bytes(data: Uint8Array): Promise<Uint8Array> {
  const buf = await crypto.subtle.digest("SHA-256", data);
  return new Uint8Array(buf);
}

export async function sha256Utf8(text: string): Promise<Uint8Array> {
  return sha256Bytes(new TextEncoder().encode(text));
}

export function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i]!.toString(16).padStart(2, "0");
  }
  return out;
}

export function hexToBytes16(hex: string): Uint8Array {
  if (!DEVICE_ID_RE.test(hex)) {
    throw new Error("invalid 32-char lowercase hex id");
  }
  const out = new Uint8Array(16);
  for (let i = 0; i < 16; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

export function uuidToBytes16(uuid: string): Uint8Array {
  if (!UUID_RE.test(uuid)) {
    throw new Error("invalid lowercase canonical UUID");
  }
  const compact = uuid.replace(/-/g, "");
  const out = new Uint8Array(16);
  for (let i = 0; i < 16; i++) {
    out[i] = parseInt(compact.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

export function bytes16ToUuid(bytes: Uint8Array): string {
  if (bytes.length !== 16) {
    throw new Error("expected 16 UUID bytes");
  }
  const h = bytesToHex(bytes);
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20, 32)}`;
}

/**
 * Constant-time equality over arbitrary UTF-8 strings (hashes both sides to 32 bytes first
 * so mismatched lengths never leak via early return or RangeError).
 */
export async function constantTimeEqualStrings(a: string, b: string): Promise<boolean> {
  const [da, db] = await Promise.all([sha256Utf8(a), sha256Utf8(b)]);
  return crypto.subtle.timingSafeEqual(da, db);
}

export function constantTimeEqualBytes32(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== 32 || b.byteLength !== 32) {
    return false;
  }
  return crypto.subtle.timingSafeEqual(a, b);
}

/**
 * Self-authenticating Durable Object account ID derivation:
 * `hex(SHA-256("superapp-do-v1:" || auth_token)[0..16])`.
 */
export async function deriveExpectedAccountId(authToken: string): Promise<string> {
  const digest = await sha256Utf8(`superapp-do-v1:${authToken}`);
  return bytesToHex(digest.subarray(0, 16));
}

export class PayloadTooLargeError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "PayloadTooLargeError";
  }
}

export class WireFormatError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "WireFormatError";
  }
}

/**
 * Streams a Request body while enforcing a hard byte ceiling BEFORE buffering into memory.
 */
export async function readBoundedBody(request: Request, maxBytes: number): Promise<Uint8Array> {
  const clHeader = request.headers.get("content-length");
  if (clHeader !== null) {
    const parsed = Number(clHeader);
    if (Number.isFinite(parsed) && parsed > maxBytes) {
      throw new PayloadTooLargeError(`content-length ${parsed} exceeds ${maxBytes} bytes`);
    }
  }
  if (!request.body) {
    return new Uint8Array(0);
  }
  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    if (!value) continue;
    total += value.byteLength;
    if (total > maxBytes) {
      try {
        await reader.cancel();
      } catch {
        // ignore cancel errors
      }
      throw new PayloadTooLargeError(`request body exceeds ${maxBytes} bytes`);
    }
    chunks.push(value);
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

/**
 * Decodes a binary `POST /push` request body:
 * `[1B ver=1][16B device_id][2B count_be]` + count × `[16B batch_id][4B payload_len_be][payload]`
 */
export function decodePushFrame(buf: Uint8Array): DecodedPushFrame {
  if (buf.byteLength < 19) {
    throw new WireFormatError("push frame shorter than 19-byte header");
  }
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const ver = view.getUint8(0);
  if (ver !== WIRE_VERSION) {
    throw new WireFormatError(`unsupported push wire version: ${ver}`);
  }
  const deviceId = bytesToHex(buf.subarray(1, 17));
  const count = view.getUint16(17, false);
  if (count < 1 || count > MAX_BATCHES_PER_PUSH) {
    throw new WireFormatError(`batch count ${count} out of bounds (1..=${MAX_BATCHES_PER_PUSH})`);
  }
  let offset = 19;
  const batches: PushBatchFrame[] = [];
  for (let i = 0; i < count; i++) {
    if (offset + 20 > buf.byteLength) {
      throw new WireFormatError(`truncated batch header at index ${i}`);
    }
    const batchId = bytes16ToUuid(buf.subarray(offset, offset + 16));
    offset += 16;
    const payloadLen = view.getUint32(offset, false);
    offset += 4;
    if (payloadLen < MIN_BATCH_PAYLOAD_BYTES) {
      throw new WireFormatError(`batch ${i} payload length ${payloadLen} below AEAD minimum ${MIN_BATCH_PAYLOAD_BYTES}`);
    }
    if (payloadLen > MAX_BATCH_PAYLOAD_BYTES) {
      throw new PayloadTooLargeError(`batch ${i} payload length ${payloadLen} exceeds ${MAX_BATCH_PAYLOAD_BYTES}`);
    }
    if (offset + payloadLen > buf.byteLength) {
      throw new WireFormatError(`truncated batch payload at index ${i}`);
    }
    const payload = buf.slice(offset, offset + payloadLen);
    offset += payloadLen;
    batches.push({ batchId, payload });
  }
  if (offset !== buf.byteLength) {
    throw new WireFormatError(`trailing ${buf.byteLength - offset} bytes in push frame`);
  }
  return { deviceId, batches };
}

/**
 * Encodes a binary `POST /push` request body (used by tests and clients).
 */
export function encodePushFrame(deviceId: string, batches: PushBatchFrame[]): Uint8Array {
  const devBytes = hexToBytes16(deviceId);
  let total = 19;
  for (const b of batches) {
    total += 20 + b.payload.byteLength;
  }
  const out = new Uint8Array(total);
  const view = new DataView(out.buffer);
  view.setUint8(0, WIRE_VERSION);
  out.set(devBytes, 1);
  view.setUint16(17, batches.length, false);
  let offset = 19;
  for (const b of batches) {
    out.set(uuidToBytes16(b.batchId), offset);
    offset += 16;
    view.setUint32(offset, b.payload.byteLength, false);
    offset += 4;
    out.set(b.payload, offset);
    offset += b.payload.byteLength;
  }
  return out;
}

/**
 * Encodes a binary `GET /pull` response body:
 * `[4B hdr_len_be][hdr_json]` + count × `[8B server_seq_be][16B batch_id][16B origin][4B payload_len_be][payload]`
 */
export function encodePullResponse(header: PullResponseHeader, rows: PullBatchRow[]): Uint8Array {
  const hdrBytes = new TextEncoder().encode(JSON.stringify(header));
  let total = 4 + hdrBytes.byteLength;
  for (const r of rows) {
    total += 44 + r.payload.byteLength;
  }
  const out = new Uint8Array(total);
  const view = new DataView(out.buffer);
  view.setUint32(0, hdrBytes.byteLength, false);
  out.set(hdrBytes, 4);
  let offset = 4 + hdrBytes.byteLength;
  for (const r of rows) {
    view.setBigUint64(offset, BigInt(r.serverSeq), false);
    offset += 8;
    out.set(uuidToBytes16(r.batchId), offset);
    offset += 16;
    out.set(hexToBytes16(r.origin), offset);
    offset += 16;
    view.setUint32(offset, r.payload.byteLength, false);
    offset += 4;
    out.set(r.payload, offset);
    offset += r.payload.byteLength;
  }
  return out;
}

/**
 * Decodes a binary `GET /pull` response body (used by Vitest integration tests).
 */
export function decodePullResponse(buf: Uint8Array): {
  header: PullResponseHeader;
  rows: PullBatchRow[];
} {
  if (buf.byteLength < 4) {
    throw new WireFormatError("pull response shorter than 4-byte header length");
  }
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const hdrLen = view.getUint32(0, false);
  if (4 + hdrLen > buf.byteLength) {
    throw new WireFormatError("truncated pull response header JSON");
  }
  const header = JSON.parse(new TextDecoder().decode(buf.subarray(4, 4 + hdrLen))) as PullResponseHeader;
  let offset = 4 + hdrLen;
  const rows: PullBatchRow[] = [];
  for (let i = 0; i < header.batch_count; i++) {
    if (offset + 44 > buf.byteLength) {
      throw new WireFormatError(`truncated pull batch header at index ${i}`);
    }
    const serverSeq = Number(view.getBigUint64(offset, false));
    offset += 8;
    const batchId = bytes16ToUuid(buf.subarray(offset, offset + 16));
    offset += 16;
    const origin = bytesToHex(buf.subarray(offset, offset + 16));
    offset += 16;
    const payloadLen = view.getUint32(offset, false);
    offset += 4;
    if (offset + payloadLen > buf.byteLength) {
      throw new WireFormatError(`truncated pull batch payload at index ${i}`);
    }
    const payload = buf.slice(offset, offset + payloadLen);
    offset += payloadLen;
    rows.push({ serverSeq, batchId, origin, payload });
  }
  if (offset !== buf.byteLength) {
    throw new WireFormatError(`trailing ${buf.byteLength - offset} bytes in pull response`);
  }
  return { header, rows };
}
