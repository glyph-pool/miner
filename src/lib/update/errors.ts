export class UpdateError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = "UpdateError";
    this.code = code;
  }
}
