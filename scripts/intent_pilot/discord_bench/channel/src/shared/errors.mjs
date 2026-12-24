// Typed error shared by both hosts so negative controls can assert stable codes.
export class HostError extends Error {
  constructor(code, message, detail) {
    super(message);
    this.name = 'HostError';
    this.code = code;
    if (detail !== undefined) this.detail = detail;
  }
}

export function fail(code, message, detail) {
  throw new HostError(code, message, detail);
}

export function errorInfo(err) {
  return {
    name: err && err.name ? err.name : typeof err,
    code: err && err.code ? err.code : null,
    message: String(err && err.message ? err.message : err),
  };
}
