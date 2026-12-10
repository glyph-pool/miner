import { z } from "zod";

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export const LEDGER_READ_TIMEOUT_MS = 10_000;

export type PayoutsErrorCode =
  | "payouts.unconfigured"
  | "payouts.auth"
  | "payouts.unsupported"
  | "payouts.unreachable"
  | "payouts.timeout"
  | "payouts.invalid"
  | "payouts.http";

export class PayoutsError extends Error {
  readonly code: PayoutsErrorCode;
  readonly status: number | null;

  constructor(code: PayoutsErrorCode, message: string, status: number | null = null) {
    super(message);
    this.name = "PayoutsError";
    this.code = code;
    this.status = status;
  }
}

const decimal = z.string().regex(/^(0|[1-9][0-9]*)$/);
const timestamp = z.string().min(1);

const balanceSchema = z.object({
  currency: z.string().min(1),
  available: decimal,
  reserved: decimal,
  paid: decimal,
});

const creditRowSchema = z.object({
  shareId: z.string().min(1),
  mode: z.enum(["solo", "pplns"]),
  workEpoch: z.number().int().nonnegative(),
  providerScore: decimal,
  providerShift: z.number().int().nonnegative(),
  weight: decimal,
  evidence: z.enum(["onchain", "epoch_close"]),
  createdAt: timestamp,
});

const payoutSchema = z.object({
  id: z.string().min(1),
  amount: decimal,
  status: z.enum(["requested", "approved", "paid", "cancelled"]),
  txReference: z.string().min(1).nullable(),
  requestedAt: timestamp,
  approvedAt: timestamp.nullable(),
  paidAt: timestamp.nullable(),
  cancelledAt: timestamp.nullable(),
});

const creditsResponseSchema = z.object({ credits: z.array(creditRowSchema) });

const payoutsResponseSchema = z.object({ payouts: z.array(payoutSchema) });

const SNAPSHOT_CREDIT_LIMIT = 50;

export type LedgerBalance = z.infer<typeof balanceSchema>;
export type CreditRow = z.infer<typeof creditRowSchema>;
export type PayoutRequest = z.infer<typeof payoutSchema>;
export interface RigLedger {
  balance: LedgerBalance;
  credits: CreditRow[];
  payouts: PayoutRequest[];
}

export interface PayoutsClientOptions {
  apiUrl: string;
  rigToken: string;
  fetchImpl?: FetchLike;
  timeoutMs?: number;
}

function statusError(status: number): PayoutsError {
  if (status === 401 || status === 403) {
    return new PayoutsError(
      "payouts.auth",
      "the pool rejected the rig credential (revoked, banned, or unknown)",
      status,
    );
  }
  if (status === 404 || status === 405) {
    return new PayoutsError(
      "payouts.unsupported",
      "the pool exposes no rig-scoped ledger endpoint",
      status,
    );
  }
  return new PayoutsError(
    "payouts.http",
    `the pool ledger request failed (HTTP ${String(status)})`,
    status,
  );
}

/**
 * Read-only client for the pool's rig-scoped ledger surface.
 *
 * Only the rig credential is sent, only to the configured pool origin, and
 * only on GET requests. Responses are validated before they reach the UI; a
 * malformed or unexpected body is reported, never rendered.
 */
export class PayoutsClient {
  private readonly base: string;
  private readonly rigToken: string;
  private readonly fetchImpl: FetchLike;
  private readonly timeoutMs: number;

  constructor(options: PayoutsClientOptions) {
    this.base = options.apiUrl.replace(/\/+$/, "");
    this.rigToken = options.rigToken.trim();
    this.fetchImpl = options.fetchImpl ?? ((input, init) => globalThis.fetch(input, init));
    this.timeoutMs = options.timeoutMs ?? LEDGER_READ_TIMEOUT_MS;
  }

  private async get<T>(path: string, schema: z.ZodType<T>): Promise<T> {
    if (this.rigToken.length === 0) {
      throw new PayoutsError("payouts.unconfigured", "no rig credential is configured");
    }
    const signal =
      typeof AbortSignal.timeout === "function" ? AbortSignal.timeout(this.timeoutMs) : undefined;
    let response: Response;
    try {
      response = await this.fetchImpl(`${this.base}${path}`, {
        method: "GET",
        redirect: "error",
        headers: { Accept: "application/json", Authorization: `Bearer ${this.rigToken}` },
        ...(signal === undefined ? {} : { signal }),
      });
    } catch (error) {
      if (
        error instanceof Error &&
        (error.name === "TimeoutError" ||
          error.name === "AbortError" ||
          error.name === "AbortSignal")
      ) {
        throw new PayoutsError(
          "payouts.timeout",
          `the pool ledger did not answer within ${String(this.timeoutMs)}ms`,
        );
      }
      throw new PayoutsError(
        "payouts.unreachable",
        `cannot reach the pool ledger: ${error instanceof Error ? error.message : String(error)}`,
      );
    }
    if (!response.ok) throw statusError(response.status);
    let json: unknown;
    try {
      json = await response.json();
    } catch {
      throw new PayoutsError(
        "payouts.invalid",
        "the pool returned a ledger response that is not JSON",
      );
    }
    const parsed = schema.safeParse(json);
    if (!parsed.success) {
      throw new PayoutsError("payouts.invalid", "the pool returned an unexpected ledger response");
    }
    return parsed.data;
  }

  /** Read the three rig-scoped surfaces together; one failure fails the snapshot. */
  async snapshot(): Promise<RigLedger> {
    const [balance, credits, payouts] = await Promise.all([
      this.get("/v1/rig/ledger/balance", balanceSchema),
      this.get(
        `/v1/rig/ledger/credits?limit=${String(SNAPSHOT_CREDIT_LIMIT)}`,
        creditsResponseSchema,
      ),
      this.get("/v1/rig/ledger/payouts", payoutsResponseSchema),
    ]);
    return { balance, credits: credits.credits, payouts: payouts.payouts };
  }
}

export type PayoutsData = RigLedger;

export function payoutsErrorMessage(error: PayoutsError): string {
  switch (error.code) {
    case "payouts.unconfigured":
      return "no rig credential configured";
    case "payouts.auth":
      return "rig credential rejected · replace it in settings";
    case "payouts.unsupported":
      return "pool has no rig-scoped ledger endpoint";
    case "payouts.timeout":
      return "ledger request timed out";
    case "payouts.unreachable":
      return `ledger unreachable · ${error.message}`;
    case "payouts.invalid":
      return `unexpected ledger response · ${error.message}`;
    case "payouts.http":
      return error.message;
  }
}
