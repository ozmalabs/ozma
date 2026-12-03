// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
/**
 * Browser codec for the Ozma Display protobuf protocol.
 *
 * A Display frame is a one-byte tag followed by a protobuf message body:
 *
 *     +---------+----------------------------+
 *     | tag (1) | protobuf payload (<=8 MiB) |
 *     +---------+----------------------------+
 *
 * The message definitions are generated from `sdk/spec/proto/ozma/v1/*.proto`
 * and consumed through the `@ozma/sdk` package. This module only adds the
 * one-byte display framing, the compact plain-object shape the browser adapter
 * renders, and a descriptor-driven wire-compatibility pass. Unknown display
 * tags and unknown protobuf fields are ignored.
 *
 * This file is the source; `protocol.js` is the checked-in esbuild bundle that
 * browsers import.
 */

import {
  ScalarType,
  create,
  fromBinary,
  toBinary,
  type DescField,
  type DescMessage,
  type MessageShape,
} from "@bufbuild/protobuf";
import {
  ActionInvokeSchema,
  DataUpdateSchema,
  DisplayDefinitionSchema,
  FieldValueSchema,
  InteractionEventSchema,
  PointerEventSchema,
  SemanticEventSchema,
  type PointerPhase,
} from "@ozma/sdk";

export const TAG_DEFINITION = 0x01;
export const TAG_DEFINITION_REF = 0x02;
export const TAG_DEFINITION_PATCH = 0x03;
export const TAG_SCENE_COMMIT = 0x04;
export const TAG_DATA_UPDATE = 0x05;
export const TAG_ACTION_INVOKE = 0x06;
export const TAG_INTERACTION_EVENT = 0x07;
export const TAG_SCENE_SNAPSHOT = 0x08;

export const TAG_NAMES: Readonly<Record<number, string>> = Object.freeze({
  [TAG_DEFINITION]: "definition",
  [TAG_DEFINITION_REF]: "definition_ref",
  [TAG_DEFINITION_PATCH]: "definition_patch",
  [TAG_SCENE_COMMIT]: "scene_commit",
  [TAG_DATA_UPDATE]: "data_update",
  [TAG_ACTION_INVOKE]: "action_invoke",
  [TAG_INTERACTION_EVENT]: "interaction_event",
  [TAG_SCENE_SNAPSHOT]: "scene_snapshot",
});

export const WIRE_VARINT = 0;
export const WIRE_FIXED64 = 1;
export const WIRE_LEN = 2;
export const WIRE_START_GROUP = 3;
export const WIRE_END_GROUP = 4;
export const WIRE_FIXED32 = 5;

export const HEADER_LEN = 1;
export const MAX_PAYLOAD_LEN = 8 * 1024 * 1024;

export const FIELD_VALUE_KIND = Object.freeze({
  INTEGER: "integer",
  UNSIGNED: "unsigned",
  REAL: "real",
  FLAG: "flag",
  TEXT: "text",
  ENUM: "enum",
  BLOB: "blob",
  TIMESTAMP: "timestamp",
} as const);

export type FieldValueKind =
  (typeof FIELD_VALUE_KIND)[keyof typeof FIELD_VALUE_KIND];

export const POINTER_PHASE = Object.freeze({
  UNSPECIFIED: 0,
  DOWN: 1,
  MOVE: 2,
  UP: 3,
  CANCEL: 4,
  WHEEL: 5,
} as const);

const TEXT_ENCODER = new TextEncoder();
const TEXT_DECODER = new TextDecoder("utf-8");
const UINT64_MASK = 0xffffffffffffffffn;
const MAX_SAFE_BIGINT = BigInt(Number.MAX_SAFE_INTEGER);
const MIN_SAFE_BIGINT = BigInt(Number.MIN_SAFE_INTEGER);

export type BytesLike =
  | Uint8Array
  | ArrayBuffer
  | ArrayBufferView
  | readonly number[];

export class DisplayProtocolError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "DisplayProtocolError";
  }
}

export class EmptyFrameError extends DisplayProtocolError {
  constructor(message = "empty display frame: expected a one-byte tag") {
    super(message);
    this.name = "EmptyFrameError";
  }
}

export class TruncatedFrameError extends DisplayProtocolError {
  constructor(message: string) {
    super(message);
    this.name = "TruncatedFrameError";
  }
}

export class InvalidFrameError extends DisplayProtocolError {
  constructor(message: string) {
    super(message);
    this.name = "InvalidFrameError";
  }
}

/* ------------------------------------------------------------------------- */
/* Generic byte helpers                                                       */
/* ------------------------------------------------------------------------- */

/** Coerce an ArrayBuffer, typed array, DataView, or byte array to Uint8Array. */
export function asBytes(input: BytesLike): Uint8Array {
  if (input instanceof Uint8Array) return input;
  if (input instanceof ArrayBuffer) return new Uint8Array(input);
  if (ArrayBuffer.isView(input)) {
    return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
  }
  if (Array.isArray(input)) return Uint8Array.from(input);
  throw new TypeError(
    "expected an ArrayBuffer, typed array, DataView, or byte array",
  );
}

export function concatBytes(parts: readonly BytesLike[]): Uint8Array {
  const arrays = parts.map(asBytes);
  let length = 0;
  for (const part of arrays) length += part.length;
  const out = new Uint8Array(length);
  let offset = 0;
  for (const part of arrays) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

function toBigInt(
  value: bigint | number | string,
  label = "value",
): bigint {
  if (typeof value === "bigint") return value;
  if (typeof value === "number") {
    if (!Number.isFinite(value) || !Number.isInteger(value)) {
      throw new TypeError(`${label} must be an integer`);
    }
    return BigInt(value);
  }
  if (typeof value === "string" && /^-?\d+$/.test(value.trim())) {
    return BigInt(value.trim());
  }
  throw new TypeError(`${label} must be an integer`);
}

function bigintToValue(value: bigint): number | bigint {
  return value >= MIN_SAFE_BIGINT && value <= MAX_SAFE_BIGINT
    ? Number(value)
    : value;
}

function toUnsigned64(
  value: bigint | number | string,
  label: string,
): bigint {
  const result = toBigInt(value, label);
  if (result < 0n || result > UINT64_MASK) {
    throw new RangeError(`${label} must be an unsigned 64-bit integer`);
  }
  return result;
}

function toSigned64Bits(
  value: bigint | number | string,
  label: string,
): bigint {
  return BigInt.asUintN(64, toBigInt(value, label));
}

function appendText(bytes: Uint8Array): string {
  return TEXT_DECODER.decode(bytes);
}

/* ------------------------------------------------------------------------- */
/* Varints and zigzag                                                         */
/* ------------------------------------------------------------------------- */

/** Encode a non-negative integer as a protobuf base-128 varint. */
export function encodeVarint(value: bigint | number | string): Uint8Array {
  let remaining = toBigInt(value, "varint value");
  if (remaining < 0n) {
    throw new RangeError("varint value must be non-negative");
  }
  const out: number[] = [];
  do {
    let byte = Number(remaining & 0x7fn);
    remaining >>= 7n;
    if (remaining !== 0n) byte |= 0x80;
    out.push(byte);
  } while (remaining !== 0n);
  return Uint8Array.from(out);
}

/**
 * Read a varint. Returns `{ value: bigint, offset }`.
 *
 * A varint has at most ten bytes. Truncated input and values wider than 64
 * bits are rejected.
 */
export function readVarint(
  bytesLike: BytesLike,
  offset = 0,
  end?: number,
): { value: bigint; offset: number } {
  const bytes = asBytes(bytesLike);
  const limit = end === undefined ? bytes.length : end;
  if (!Number.isInteger(offset) || offset < 0 || offset > limit) {
    throw new RangeError("invalid varint offset");
  }
  let result = 0n;
  let shift = 0n;
  for (let index = 0; index < 10; index += 1) {
    if (offset >= limit) {
      throw new TruncatedFrameError(`truncated varint at byte ${offset}`);
    }
    const byte = bytes[offset] as number;
    offset += 1;
    result |= BigInt(byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) {
      if (result > UINT64_MASK) {
        throw new InvalidFrameError("varint value exceeds 64 bits");
      }
      return { value: result, offset };
    }
    shift += 7n;
  }
  throw new InvalidFrameError("varint is longer than ten bytes");
}

/** Convenience wrapper returning a number when safe, otherwise a bigint. */
export function decodeVarint(
  bytesLike: BytesLike,
  offset = 0,
  end?: number,
): { value: number | bigint; offset: number } {
  const { value, offset: next } = readVarint(bytesLike, offset, end);
  return { value: bigintToValue(value), offset: next };
}

/** Map a signed integer to its unsigned zigzag representation. */
export function zigzagEncode(value: bigint | number | string): bigint {
  const signed = toBigInt(value, "zigzag value");
  return signed >= 0n ? signed << 1n : ((-signed) << 1n) - 1n;
}

/** Map an unsigned zigzag representation back to a signed integer. */
export function zigzagDecode(value: bigint | number | string): bigint {
  const unsigned = toBigInt(value, "zigzag value");
  if (unsigned < 0n) throw new RangeError("zigzag value must be non-negative");
  return (unsigned >> 1n) ^ -(unsigned & 1n);
}

/* ------------------------------------------------------------------------- */
/* Generic wire walker                                                        */
/* ------------------------------------------------------------------------- */

function readKey(
  bytes: Uint8Array,
  offset: number,
  end: number,
): { fieldNumber: number; wireType: number; offset: number } {
  const { value, offset: next } = readVarint(bytes, offset, end);
  if (value === 0n) throw new InvalidFrameError("protobuf key is zero");
  if (value > 0xffffffffn) {
    throw new InvalidFrameError("protobuf key is too large");
  }
  const key = Number(value);
  const wireType = key & 0x7;
  const fieldNumber = Math.floor(key / 8);
  if (fieldNumber < 1) {
    throw new InvalidFrameError("protobuf field number is zero");
  }
  if (wireType > WIRE_FIXED32) {
    throw new InvalidFrameError(`invalid protobuf wire type ${wireType}`);
  }
  return { fieldNumber, wireType, offset: next };
}

function ensureAvailable(
  offset: number,
  count: number,
  end: number,
  what: string,
): void {
  if (offset + count > end) {
    throw new TruncatedFrameError(`truncated ${what}`);
  }
}

function readLength(
  bytes: Uint8Array,
  offset: number,
  end: number,
): { length: number; offset: number } {
  const { value, offset: next } = readVarint(bytes, offset, end);
  if (value > BigInt(end - next)) {
    throw new TruncatedFrameError(
      "length-delimited field extends past the payload",
    );
  }
  return { length: Number(value), offset: next };
}

function skipField(
  bytes: Uint8Array,
  offset: number,
  end: number,
  fieldNumber: number,
  wireType: number,
  depth = 0,
): number {
  if (depth > 64) {
    throw new InvalidFrameError("protobuf group nesting is too deep");
  }
  switch (wireType) {
    case WIRE_VARINT:
      return readVarint(bytes, offset, end).offset;
    case WIRE_FIXED64:
      ensureAvailable(offset, 8, end, "64-bit field");
      return offset + 8;
    case WIRE_LEN: {
      const { length, offset: next } = readLength(bytes, offset, end);
      return next + length;
    }
    case WIRE_START_GROUP: {
      let cursor = offset;
      while (true) {
        const key = readKey(bytes, cursor, end);
        cursor = key.offset;
        if (key.wireType === WIRE_END_GROUP) {
          if (key.fieldNumber !== fieldNumber) {
            throw new InvalidFrameError("mismatched protobuf end-group");
          }
          return cursor;
        }
        cursor = skipField(
          bytes,
          cursor,
          end,
          key.fieldNumber,
          key.wireType,
          depth + 1,
        );
      }
    }
    case WIRE_END_GROUP:
      throw new InvalidFrameError("unexpected protobuf end-group");
    case WIRE_FIXED32:
      ensureAvailable(offset, 4, end, "32-bit field");
      return offset + 4;
    default:
      throw new InvalidFrameError(`invalid protobuf wire type ${wireType}`);
  }
}

function fieldIndex(schema: DescMessage): Map<number, DescField> {
  let index = FIELD_INDEX.get(schema);
  if (index === undefined) {
    index = new Map(schema.fields.map((field) => [field.number, field]));
    FIELD_INDEX.set(schema, index);
  }
  return index;
}

const FIELD_INDEX = new WeakMap<DescMessage, Map<number, DescField>>();

function scalarWireType(scalar: ScalarType): number {
  switch (scalar) {
    case ScalarType.DOUBLE:
    case ScalarType.FIXED64:
    case ScalarType.SFIXED64:
      return WIRE_FIXED64;
    case ScalarType.FLOAT:
    case ScalarType.FIXED32:
    case ScalarType.SFIXED32:
      return WIRE_FIXED32;
    case ScalarType.STRING:
    case ScalarType.BYTES:
      return WIRE_LEN;
    default:
      return WIRE_VARINT;
  }
}

function isPackable(scalar: ScalarType): boolean {
  return scalar !== ScalarType.STRING && scalar !== ScalarType.BYTES;
}

function expectedWireTypes(field: DescField): number[] {
  switch (field.fieldKind) {
    case "scalar":
      return [scalarWireType(field.scalar)];
    case "enum":
      return [WIRE_VARINT];
    case "message":
      return [field.delimitedEncoding ? WIRE_START_GROUP : WIRE_LEN];
    case "list":
      if (field.listKind === "message") {
        return [field.delimitedEncoding ? WIRE_START_GROUP : WIRE_LEN];
      }
      if (field.listKind === "enum") {
        return field.packed ? [WIRE_LEN, WIRE_VARINT] : [WIRE_VARINT];
      }
      return field.packed && isPackable(field.scalar)
        ? [WIRE_LEN, scalarWireType(field.scalar)]
        : [scalarWireType(field.scalar)];
    case "map":
      return [WIRE_LEN];
  }
}

function hasField(bytes: Uint8Array, fieldNumber: number): boolean {
  let offset = 0;
  while (offset < bytes.length) {
    const key = readKey(bytes, offset, bytes.length);
    if (key.fieldNumber === fieldNumber) return true;
    offset = skipField(
      bytes,
      key.offset,
      bytes.length,
      key.fieldNumber,
      key.wireType,
    );
  }
  return false;
}

function mapValueWireType(
  field: Extract<DescField, { fieldKind: "map" }>,
): number {
  switch (field.mapKind) {
    case "scalar":
      return scalarWireType(field.scalar);
    case "enum":
      return WIRE_VARINT;
    case "message":
      return WIRE_LEN;
  }
}

function sanitizeMapEntry(
  field: Extract<DescField, { fieldKind: "map" }>,
  bytes: Uint8Array,
  depth: number,
): Uint8Array {
  const parts: Uint8Array[] = [];
  let changed = false;
  let offset = 0;
  while (offset < bytes.length) {
    const start = offset;
    const key = readKey(bytes, offset, bytes.length);
    const valueEnd = skipField(
      bytes,
      key.offset,
      bytes.length,
      key.fieldNumber,
      key.wireType,
    );
    offset = valueEnd;

    const expected =
      key.fieldNumber === 1
        ? scalarWireType(field.mapKey)
        : key.fieldNumber === 2
          ? mapValueWireType(field)
          : undefined;
    if (expected === undefined || key.wireType !== expected) {
      if (expected !== undefined) changed = true;
      if (expected === undefined) parts.push(bytes.subarray(start, valueEnd));
      continue;
    }

    if (
      key.fieldNumber === 2 &&
      key.wireType === WIRE_LEN &&
      field.mapKind === "message"
    ) {
      const { length, offset: payloadStart } = readLength(
        bytes,
        key.offset,
        bytes.length,
      );
      const payload = bytes.subarray(payloadStart, payloadStart + length);
      const sanitized = sanitizeMessage(field.message, payload, depth + 1);
      if (sanitized !== payload) {
        changed = true;
        parts.push(
          bytes.subarray(start, key.offset),
          encodeVarint(sanitized.length),
          sanitized,
        );
        continue;
      }
    }
    parts.push(bytes.subarray(start, valueEnd));
  }
  return changed ? concatBytes(parts) : bytes;
}

/**
 * Drop known fields whose wire type does not match the generated descriptor.
 *
 * protobuf-es' binary reader dispatches by field number only and does not
 * check the wire type before reading. A wrong-wire known field can therefore
 * consume unrelated bytes or throw. Proto3 parsers treat such a field as
 * unknown, which is what the previous dependency-free decoder did. This pass
 * preserves that behaviour while keeping the generated schema canonical: the
 * expected wire type comes from `@ozma/sdk` descriptors, not a local copy.
 */
function sanitizeMessage(
  schema: DescMessage,
  bytes: Uint8Array,
  depth = 0,
): Uint8Array {
  if (depth > 100) {
    throw new InvalidFrameError("protobuf message nesting is too deep");
  }
  const fields = fieldIndex(schema);
  const parts: Uint8Array[] = [];
  let changed = false;
  let offset = 0;
  while (offset < bytes.length) {
    const start = offset;
    const key = readKey(bytes, offset, bytes.length);
    const valueEnd = skipField(
      bytes,
      key.offset,
      bytes.length,
      key.fieldNumber,
      key.wireType,
    );
    offset = valueEnd;

    const field = fields.get(key.fieldNumber);
    if (field === undefined) {
      parts.push(bytes.subarray(start, valueEnd));
      continue;
    }

    if (!expectedWireTypes(field).includes(key.wireType)) {
      changed = true;
      continue;
    }

    if (
      field.fieldKind === "message" &&
      key.wireType === WIRE_LEN
    ) {
      const { length, offset: payloadStart } = readLength(
        bytes,
        key.offset,
        bytes.length,
      );
      const payload = bytes.subarray(payloadStart, payloadStart + length);
      const sanitized = sanitizeMessage(field.message, payload, depth + 1);
      if (sanitized !== payload) {
        changed = true;
        parts.push(
          bytes.subarray(start, key.offset),
          encodeVarint(sanitized.length),
          sanitized,
        );
        continue;
      }
    } else if (
      field.fieldKind === "list" &&
      field.listKind === "message" &&
      key.wireType === WIRE_LEN
    ) {
      const { length, offset: payloadStart } = readLength(
        bytes,
        key.offset,
        bytes.length,
      );
      const payload = bytes.subarray(payloadStart, payloadStart + length);
      const sanitized = sanitizeMessage(field.message, payload, depth + 1);
      if (sanitized !== payload) {
        changed = true;
        parts.push(
          bytes.subarray(start, key.offset),
          encodeVarint(sanitized.length),
          sanitized,
        );
        continue;
      }
    } else if (field.fieldKind === "map" && key.wireType === WIRE_LEN) {
      const { length, offset: payloadStart } = readLength(
        bytes,
        key.offset,
        bytes.length,
      );
      const payload = bytes.subarray(payloadStart, payloadStart + length);
      const sanitized = sanitizeMapEntry(field, payload, depth);
      if (sanitized !== payload) {
        changed = true;
        parts.push(
          bytes.subarray(start, key.offset),
          encodeVarint(sanitized.length),
          sanitized,
        );
        continue;
      }
    }

    parts.push(bytes.subarray(start, valueEnd));
  }
  return changed ? concatBytes(parts) : bytes;
}

function mapDecodeError(error: unknown): DisplayProtocolError {
  if (error instanceof DisplayProtocolError) return error;
  const message = error instanceof Error ? error.message : String(error);
  if (/premature EOF|truncated|invalid varint|outside the bounds/i.test(message)) {
    return new TruncatedFrameError(`truncated protobuf payload: ${message}`);
  }
  return new InvalidFrameError(`invalid protobuf payload: ${message}`);
}

function parseMessage<Desc extends DescMessage>(
  schema: Desc,
  sanitized: Uint8Array,
): MessageShape<Desc> {
  try {
    return fromBinary(schema, sanitized);
  } catch (error) {
    throw mapDecodeError(error);
  }
}

function readMessage<Desc extends DescMessage>(
  schema: Desc,
  bytes: Uint8Array,
): MessageShape<Desc> {
  return parseMessage(schema, sanitizeMessage(schema, bytes));
}

/* ------------------------------------------------------------------------- */
/* DisplayDefinition (tag 1)                                                  */
/* ------------------------------------------------------------------------- */

export interface DecodedDefinition {
  id: string;
  version: number;
  hash: Uint8Array | null;
  definitionJson: string | null;
  definitionJsonBytes: Uint8Array | null;
  definition: unknown;
  compressed: boolean;
}

/**
 * Decode a DisplayDefinition payload.
 *
 * Returns `{ id, version, hash, definitionJson, definitionJsonBytes,
 * definition, compressed }`. `definition` is the parsed definition JSON, or
 * null when only a compressed payload was supplied.
 */
export function decodeDefinition(bytesLike: BytesLike): DecodedDefinition {
  const bytes = asBytes(bytesLike);
  const sanitized = sanitizeMessage(DisplayDefinitionSchema, bytes);
  const message = parseMessage(DisplayDefinitionSchema, sanitized);
  const hasHash = hasField(sanitized, 3);
  const hasJson = hasField(sanitized, 4);
  const definitionJson = hasJson ? appendText(message.definitionJson) : null;
  let definition: unknown = null;
  if (definitionJson !== null) {
    try {
      definition = JSON.parse(definitionJson);
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      throw new InvalidFrameError(
        `definition_json is not valid JSON: ${reason}`,
      );
    }
  }
  return {
    id: message.id,
    version: message.version,
    hash: hasHash ? message.hash : null,
    definitionJson,
    definitionJsonBytes: hasJson ? message.definitionJson : null,
    definition,
    compressed: hasField(sanitized, 5),
  };
}

/* ------------------------------------------------------------------------- */
/* DataUpdate / FieldValue (tag 5)                                            */
/* ------------------------------------------------------------------------- */

export interface DecodedFieldValue {
  fieldId: number;
  kind: FieldValueKind | null;
  value: number | bigint | boolean | string | Uint8Array | undefined;
}

function fieldValueFromMessage(
  message: MessageShape<typeof FieldValueSchema>,
): DecodedFieldValue {
  const result: DecodedFieldValue = {
    fieldId: message.fieldId,
    kind: null,
    value: undefined,
  };
  const value = message.value;
  switch (value.case) {
    case "integer":
      result.kind = FIELD_VALUE_KIND.INTEGER;
      result.value = bigintToValue(value.value);
      break;
    case "unsigned":
      result.kind = FIELD_VALUE_KIND.UNSIGNED;
      result.value = bigintToValue(value.value);
      break;
    case "real":
      result.kind = FIELD_VALUE_KIND.REAL;
      result.value = value.value;
      break;
    case "flag":
      result.kind = FIELD_VALUE_KIND.FLAG;
      result.value = value.value;
      break;
    case "text":
      result.kind = FIELD_VALUE_KIND.TEXT;
      result.value = value.value;
      break;
    case "enumValue":
      result.kind = FIELD_VALUE_KIND.ENUM;
      result.value = value.value;
      break;
    case "blob":
      result.kind = FIELD_VALUE_KIND.BLOB;
      result.value = value.value;
      break;
    case "timestampMicros":
      result.kind = FIELD_VALUE_KIND.TIMESTAMP;
      result.value = bigintToValue(value.value);
      break;
    case undefined:
      break;
  }
  return result;
}

/** Decode one FieldValue message (no frame tag). */
export function decodeFieldValue(bytesLike: BytesLike): DecodedFieldValue {
  return fieldValueFromMessage(
    readMessage(FieldValueSchema, asBytes(bytesLike)),
  );
}

export interface DecodedDataUpdate {
  definitionVersion: number;
  values: DecodedFieldValue[];
  sequence: number | bigint | null;
  timestampMicros: number | bigint | null;
}

/** Decode a DataUpdate payload into a compact plain object. */
export function decodeDataUpdate(bytesLike: BytesLike): DecodedDataUpdate {
  const message = readMessage(DataUpdateSchema, asBytes(bytesLike));
  return {
    definitionVersion: message.definitionVersion,
    values: message.values.map(fieldValueFromMessage),
    sequence:
      message.sequence === undefined ? null : bigintToValue(message.sequence),
    timestampMicros:
      message.timestampMicros === undefined
        ? null
        : bigintToValue(message.timestampMicros),
  };
}

/* ------------------------------------------------------------------------- */
/* ActionInvoke (tag 6)                                                       */
/* ------------------------------------------------------------------------- */

export interface ActionInvokeInput {
  actionId?: number | bigint | string;
  params?: unknown;
  idempotencyKey?: number | bigint | string;
  paramsJson?: unknown;
  timestampMicros?: number | bigint | string | null;
}

export interface DecodedActionInvoke {
  actionId: number;
  params: unknown;
  paramsJson: unknown;
  idempotencyKey: number | bigint;
  timestampMicros: number | bigint | null;
}

function paramsToBytes(params: unknown): Uint8Array {
  if (params === undefined || params === null) return new Uint8Array(0);
  if (typeof params === "string") return TEXT_ENCODER.encode(params);
  if (
    params instanceof Uint8Array ||
    params instanceof ArrayBuffer ||
    ArrayBuffer.isView(params)
  ) {
    return asBytes(params);
  }
  return TEXT_ENCODER.encode(JSON.stringify(params) ?? "undefined");
}

function parseJsonOrText(bytes: Uint8Array): unknown {
  const text = appendText(bytes);
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
}

function actionInvokeMessage(input: ActionInvokeInput): MessageShape<typeof ActionInvokeSchema> {
  const {
    actionId = 0,
    params,
    idempotencyKey = 0,
    paramsJson,
    timestampMicros,
  } = input;
  return create(ActionInvokeSchema, {
    actionId: Number(toBigInt(actionId, "actionId")),
    params:
      params !== undefined && params !== null
        ? paramsToBytes(params)
        : undefined,
    idempotencyKey: toUnsigned64(idempotencyKey, "idempotencyKey"),
    paramsJson:
      paramsJson !== undefined && paramsJson !== null
        ? paramsToBytes(paramsJson)
        : undefined,
    timestampMicros:
      timestampMicros !== undefined && timestampMicros !== null
        ? toSigned64Bits(timestampMicros, "timestampMicros")
        : undefined,
  });
}

/**
 * Encode an ActionInvoke payload (no frame tag).
 *
 * `params` may be an object (encoded as JSON), a JSON string, or raw bytes.
 * `idempotencyKey` defaults to zero, which proto3 treats as absent.
 */
export function encodeActionInvoke(
  input: ActionInvokeInput = {},
): Uint8Array {
  return toBinary(ActionInvokeSchema, actionInvokeMessage(input));
}

function actionInvokeFromMessage(
  message: MessageShape<typeof ActionInvokeSchema>,
  hasParams: boolean,
): DecodedActionInvoke {
  return {
    actionId: message.actionId,
    params: hasParams ? parseJsonOrText(message.params) : null,
    paramsJson:
      message.paramsJson === undefined
        ? null
        : parseJsonOrText(message.paramsJson),
    idempotencyKey: bigintToValue(message.idempotencyKey),
    timestampMicros:
      message.timestampMicros === undefined
        ? null
        : bigintToValue(BigInt.asIntN(64, message.timestampMicros)),
  };
}

/** Decode an ActionInvoke payload. */
export function decodeActionInvoke(bytesLike: BytesLike): DecodedActionInvoke {
  const sanitized = sanitizeMessage(ActionInvokeSchema, asBytes(bytesLike));
  return actionInvokeMessageFromWire(sanitized);
}

function actionInvokeMessageFromWire(
  sanitized: Uint8Array,
): DecodedActionInvoke {
  return actionInvokeFromMessage(
    parseMessage(ActionInvokeSchema, sanitized),
    hasField(sanitized, 2),
  );
}

/* ------------------------------------------------------------------------- */
/* InteractionEvent (tag 7)                                                   */
/* ------------------------------------------------------------------------- */

export interface PointerEventInput {
  x?: number | bigint | string;
  y?: number | bigint | string;
  phase?: number | bigint | string;
  button?: number | bigint | string | null;
  pressurePpt?: number | bigint | string | null;
  wheelDelta?: number | bigint | string | null;
}

export interface DecodedPointerEvent {
  x: number;
  y: number;
  phase: number;
  button: number | null;
  pressurePpt: number | null;
  wheelDelta: number | null;
}

function pointerEventMessage(
  input: PointerEventInput,
): MessageShape<typeof PointerEventSchema> {
  const {
    x = 0,
    y = 0,
    phase = POINTER_PHASE.UNSPECIFIED,
    button,
    pressurePpt,
    wheelDelta,
  } = input;
  return create(PointerEventSchema, {
    x: Number(toBigInt(x, "x")),
    y: Number(toBigInt(y, "y")),
    phase: Number(toBigInt(phase, "phase")) as PointerPhase,
    button:
      button !== undefined && button !== null
        ? Number(toBigInt(button, "button"))
        : undefined,
    pressurePpt:
      pressurePpt !== undefined && pressurePpt !== null
        ? Number(toBigInt(pressurePpt, "pressurePpt"))
        : undefined,
    wheelDelta:
      wheelDelta !== undefined && wheelDelta !== null
        ? Number(toBigInt(wheelDelta, "wheelDelta"))
        : undefined,
  });
}

/** Encode a PointerEvent payload. */
export function encodePointerEvent(
  input: PointerEventInput = {},
): Uint8Array {
  return toBinary(PointerEventSchema, pointerEventMessage(input));
}

function pointerEventFromMessage(
  message: MessageShape<typeof PointerEventSchema>,
): DecodedPointerEvent {
  return {
    x: message.x,
    y: message.y,
    phase: message.phase,
    button: message.button ?? null,
    pressurePpt: message.pressurePpt ?? null,
    wheelDelta: message.wheelDelta ?? null,
  };
}

/** Decode a PointerEvent payload. */
export function decodePointerEvent(
  bytesLike: BytesLike,
): DecodedPointerEvent {
  return pointerEventFromMessage(
    readMessage(PointerEventSchema, asBytes(bytesLike)),
  );
}

export interface SemanticEventInput {
  name?: string;
  params?: Record<string, unknown> | null;
}

export interface DecodedSemanticEvent {
  name: string;
  params: Record<string, string>;
}

function semanticEventMessage(
  input: SemanticEventInput,
): MessageShape<typeof SemanticEventSchema> {
  const { name = "", params = {} } = input;
  const entries = Object.entries(params ?? {}).sort(([a], [b]) =>
    a.localeCompare(b),
  );
  const values: Record<string, string> = {};
  for (const [key, value] of entries) values[key] = String(value);
  return create(SemanticEventSchema, { name: String(name), params: values });
}

/** Encode a SemanticEvent payload. */
export function encodeSemanticEvent(
  input: SemanticEventInput = {},
): Uint8Array {
  return toBinary(SemanticEventSchema, semanticEventMessage(input));
}

function semanticEventFromMessage(
  message: MessageShape<typeof SemanticEventSchema>,
): DecodedSemanticEvent {
  return { name: message.name, params: { ...message.params } };
}

/** Decode a SemanticEvent payload. */
export function decodeSemanticEvent(
  bytesLike: BytesLike,
): DecodedSemanticEvent {
  return semanticEventFromMessage(
    readMessage(SemanticEventSchema, asBytes(bytesLike)),
  );
}

export interface InteractionEventInput {
  nodeId?: number | bigint | string;
  targetId?: string | null;
  timestampMicros?: number | bigint | string | null;
  pointer?: PointerEventInput | null;
  semantic?: SemanticEventInput | null;
  action?: ActionInvokeInput | null;
}

export interface DecodedInteractionEvent {
  nodeId: number | bigint;
  targetId: string | null;
  timestampMicros: number | bigint | null;
  type: "pointer" | "semantic" | "action" | null;
  pointer: DecodedPointerEvent | null;
  semantic: DecodedSemanticEvent | null;
  action: DecodedActionInvoke | null;
}

function interactionEventMessage(
  input: InteractionEventInput,
): MessageShape<typeof InteractionEventSchema> {
  const {
    nodeId = 0,
    targetId,
    timestampMicros,
    pointer,
    semantic,
    action,
  } = input;

  let event:
    | {
        case: "pointer";
        value: MessageShape<typeof PointerEventSchema>;
      }
    | {
        case: "semantic";
        value: MessageShape<typeof SemanticEventSchema>;
      }
    | {
        case: "action";
        value: MessageShape<typeof ActionInvokeSchema>;
      }
    | { case: undefined }
    = { case: undefined };

  if (pointer !== undefined && pointer !== null) {
    event = { case: "pointer", value: pointerEventMessage(pointer) };
  } else if (semantic !== undefined && semantic !== null) {
    event = { case: "semantic", value: semanticEventMessage(semantic) };
  } else if (action !== undefined && action !== null) {
    event = { case: "action", value: actionInvokeMessage(action) };
  }

  return create(InteractionEventSchema, {
    nodeId: toUnsigned64(nodeId, "nodeId"),
    targetId:
      targetId !== undefined && targetId !== null && targetId !== ""
        ? String(targetId)
        : undefined,
    timestampMicros:
      timestampMicros !== undefined && timestampMicros !== null
        ? toSigned64Bits(timestampMicros, "timestampMicros")
        : undefined,
    event,
  });
}

/**
 * Encode an InteractionEvent payload.
 *
 * Supply one of `pointer`, `semantic`, or `action`. The action form embeds an
 * ActionInvoke, which lets a browser send an action without a separate frame.
 */
export function encodeInteractionEvent(
  input: InteractionEventInput = {},
): Uint8Array {
  return toBinary(InteractionEventSchema, interactionEventMessage(input));
}

/** Decode an InteractionEvent payload (pointer, semantic, and action forms). */
export function decodeInteractionEvent(
  bytesLike: BytesLike,
): DecodedInteractionEvent {
  const message = readMessage(InteractionEventSchema, asBytes(bytesLike));
  const result: DecodedInteractionEvent = {
    nodeId: bigintToValue(message.nodeId),
    targetId: message.targetId ?? null,
    timestampMicros:
      message.timestampMicros === undefined
        ? null
        : bigintToValue(BigInt.asIntN(64, message.timestampMicros)),
    type: null,
    pointer: null,
    semantic: null,
    action: null,
  };
  const event = message.event;
  switch (event.case) {
    case "pointer":
      result.type = "pointer";
      result.pointer = pointerEventFromMessage(event.value);
      break;
    case "semantic":
      result.type = "semantic";
      result.semantic = semanticEventFromMessage(event.value);
      break;
    case "action": {
      const actionBytes = toBinary(ActionInvokeSchema, event.value);
      result.type = "action";
      result.action = actionInvokeMessageFromWire(actionBytes);
      break;
    }
    case "key":
      // KeyEvent is intentionally not decoded; skip it so newer protocol
      // additions remain readable.
      break;
    case undefined:
      break;
  }
  return result;
}

/* ------------------------------------------------------------------------- */
/* Frame codec                                                                */
/* ------------------------------------------------------------------------- */

/** Encode `[tag][payload]`. */
export function encodeFrame(
  tag: number,
  payload: BytesLike = new Uint8Array(0),
): Uint8Array {
  if (!Number.isInteger(tag) || tag < 0 || tag > 0xff) {
    throw new RangeError(
      `display tag must be an integer in 0..255, got ${tag}`,
    );
  }
  const body = asBytes(payload);
  if (body.length > MAX_PAYLOAD_LEN) {
    throw new DisplayProtocolError(
      `display payload is ${body.length} bytes, exceeding the ${MAX_PAYLOAD_LEN} byte limit`,
    );
  }
  const frame = new Uint8Array(HEADER_LEN + body.length);
  frame[0] = tag;
  frame.set(body, HEADER_LEN);
  return frame;
}

/** Split a frame into `{ tag, payload }` without decoding the payload. */
export function splitFrame(frameLike: BytesLike): {
  tag: number;
  payload: Uint8Array;
} {
  const frame = asBytes(frameLike);
  if (frame.length === 0) throw new EmptyFrameError();
  const payload = frame.subarray(HEADER_LEN);
  if (payload.length > MAX_PAYLOAD_LEN) {
    throw new DisplayProtocolError(
      `display payload is ${payload.length} bytes, exceeding the ${MAX_PAYLOAD_LEN} byte limit`,
    );
  }
  return { tag: frame[0] as number, payload };
}

export interface DecodedFrame {
  tag: number;
  kind: string | null;
  payload: Uint8Array;
  definition?: DecodedDefinition;
  dataUpdate?: DecodedDataUpdate;
  actionInvoke?: DecodedActionInvoke;
  interactionEvent?: DecodedInteractionEvent;
}

/**
 * Decode a complete Display frame.
 *
 * Known tags are decoded into a property on the result (`definition`,
 * `dataUpdate`, `actionInvoke`, or `interactionEvent`). Unknown tags are
 * returned with their raw payload and a null `kind`; they never throw.
 */
export function decodeFrame(frameLike: BytesLike): DecodedFrame {
  const { tag, payload } = splitFrame(frameLike);
  const result: DecodedFrame = {
    tag,
    kind: TAG_NAMES[tag] ?? null,
    payload,
  };

  switch (tag) {
    case TAG_DEFINITION:
      result.definition = decodeDefinition(payload);
      return result;
    case TAG_DATA_UPDATE:
      result.dataUpdate = decodeDataUpdate(payload);
      return result;
    case TAG_ACTION_INVOKE:
      result.actionInvoke = decodeActionInvoke(payload);
      return result;
    case TAG_INTERACTION_EVENT:
      result.interactionEvent = decodeInteractionEvent(payload);
      return result;
    default:
      return result;
  }
}
