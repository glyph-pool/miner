import { UpdateError } from "./errors";

const SEMVER_PATTERN =
  /^[vV]?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
const CANONICAL_NUMBER = /^(0|[1-9]\d*)$/;
const NUMERIC_IDENTIFIER = /^\d+$/;

export interface Semver {
  readonly major: number;
  readonly minor: number;
  readonly patch: number;
  readonly prerelease: readonly string[];
  readonly build: readonly string[];
  readonly raw: string;
}

function invalid(input: string, reason: string): UpdateError {
  return new UpdateError("update.invalid_version", `${input}: ${reason}`);
}

function parseNumber(raw: string, input: string, label: string): number {
  if (!CANONICAL_NUMBER.test(raw)) {
    throw invalid(input, `${label} has a leading zero or is not a number`);
  }
  const value = Number(raw);
  if (!Number.isSafeInteger(value)) throw invalid(input, `${label} is out of range`);
  return value;
}

function parsePrerelease(raw: string | undefined, input: string): string[] {
  if (raw === undefined) return [];
  const identifiers = raw.split(".");
  for (const identifier of identifiers) {
    if (identifier.length === 0) throw invalid(input, "empty prerelease identifier");
    if (NUMERIC_IDENTIFIER.test(identifier) && !CANONICAL_NUMBER.test(identifier)) {
      throw invalid(input, `numeric prerelease identifier has a leading zero: ${identifier}`);
    }
  }
  return identifiers;
}

function parseBuild(raw: string | undefined, input: string): string[] {
  if (raw === undefined) return [];
  const identifiers = raw.split(".");
  for (const identifier of identifiers) {
    if (identifier.length === 0) throw invalid(input, "empty build identifier");
  }
  return identifiers;
}

export function parseSemver(input: string): Semver {
  const trimmed = input.trim();
  const match = SEMVER_PATTERN.exec(trimmed);
  if (match === null) throw invalid(input, "not a semantic version");
  const majorRaw = match[1];
  const minorRaw = match[2];
  const patchRaw = match[3];
  if (majorRaw === undefined || minorRaw === undefined || patchRaw === undefined) {
    throw invalid(input, "not a semantic version");
  }
  return {
    major: parseNumber(majorRaw, input, "major"),
    minor: parseNumber(minorRaw, input, "minor"),
    patch: parseNumber(patchRaw, input, "patch"),
    prerelease: parsePrerelease(match[4], input),
    build: parseBuild(match[5], input),
    raw: trimmed,
  };
}

export function isPrerelease(version: Semver): boolean {
  return version.prerelease.length > 0;
}

function compareNumbers(a: number, b: number): -1 | 0 | 1 {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

function compareNumericIdentifiers(a: string, b: string): -1 | 0 | 1 {
  if (a.length !== b.length) return a.length < b.length ? -1 : 1;
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

function compareIdentifiers(a: string, b: string): -1 | 0 | 1 {
  const aNumeric = NUMERIC_IDENTIFIER.test(a);
  const bNumeric = NUMERIC_IDENTIFIER.test(b);
  if (aNumeric && bNumeric) return compareNumericIdentifiers(a, b);
  if (aNumeric) return -1;
  if (bNumeric) return 1;
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

export function compareSemver(a: Semver, b: Semver): -1 | 0 | 1 {
  const major = compareNumbers(a.major, b.major);
  if (major !== 0) return major;
  const minor = compareNumbers(a.minor, b.minor);
  if (minor !== 0) return minor;
  const patch = compareNumbers(a.patch, b.patch);
  if (patch !== 0) return patch;

  const aPre = a.prerelease;
  const bPre = b.prerelease;
  if (aPre.length === 0 && bPre.length === 0) return 0;
  if (aPre.length === 0) return 1;
  if (bPre.length === 0) return -1;

  const length = Math.min(aPre.length, bPre.length);
  for (let index = 0; index < length; index += 1) {
    const aIdentifier = aPre[index];
    const bIdentifier = bPre[index];
    if (aIdentifier === undefined || bIdentifier === undefined) break;
    const result = compareIdentifiers(aIdentifier, bIdentifier);
    if (result !== 0) return result;
  }
  return compareNumbers(aPre.length, bPre.length);
}

export function compareVersions(a: string, b: string): -1 | 0 | 1 {
  return compareSemver(parseSemver(a), parseSemver(b));
}
