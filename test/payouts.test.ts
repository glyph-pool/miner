import { describe, expect, it } from "vitest";
import {
  type FetchLike,
  PayoutsClient,
  PayoutsController,
  PayoutsError,
  type PayoutsView,
  payoutsErrorMessage,
} from "../src/lib/payouts";

const API = "https://pool.example.test";
const TOKEN = "gpr_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopq";

const BALANCE = { currency: "QU", available: "490", reserved: "12", paid: "500" };
const CREDITS = {
  summary: null,
  credits: [
    {
      shareId: "share-1",
      mode: "solo",
      workEpoch: 42,
      providerScore: "1000",
      providerShift: 1,
      weight: "15520",
      evidence: "epoch_close",
      createdAt: "2026-12-10T00:00:00.000Z",
    },
  ],
};
const PAYOUTS = {
  payouts: [
    {
      id: "payout-1",
      amount: "500",
      status: "paid",
      txReference: "tx-rig-http-42",
      requestedAt: "2026-12-10T00:00:00.000Z",
      approvedAt: "2026-12-10T00:01:00.000Z",
      paidAt: "2026-12-10T00:02:00.000Z",
      cancelledAt: null,
    },
  ],
};

interface Call {
  url: string;
  init: RequestInit | undefined;
}

function respond(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function fakeFetch(
  handler: (path: string, init: RequestInit | undefined) => Response | Promise<Response>,
): { fetchImpl: FetchLike; calls: Call[] } {
  const calls: Call[] = [];
  return {
    calls,
    fetchImpl: async (url, init) => {
      calls.push({ url, init });
      return await handler(new URL(url).pathname, init);
    },
  };
}

function ledgerFetch(): { fetchImpl: FetchLike; calls: Call[] } {
  return fakeFetch((path) => {
    if (path.endsWith("/balance")) return respond(BALANCE);
    if (path.endsWith("/credits")) return respond(CREDITS);
    if (path.endsWith("/payouts")) return respond(PAYOUTS);
    return respond({ code: "not_found" }, 404);
  });
}

function client(fetchImpl: FetchLike, rigToken = TOKEN): PayoutsClient {
  return new PayoutsClient({ apiUrl: `${API}/`, rigToken, fetchImpl });
}

describe("payouts client", () => {
  it("reads balance, credits, and payout requests with the rig credential", async () => {
    const { fetchImpl, calls } = ledgerFetch();
    expect(await client(fetchImpl).snapshot()).toEqual({
      balance: BALANCE,
      credits: CREDITS.credits,
      payouts: PAYOUTS.payouts,
    });

    expect(calls.map((call) => call.url)).toEqual([
      `${API}/v1/rig/ledger/balance`,
      `${API}/v1/rig/ledger/credits?limit=50`,
      `${API}/v1/rig/ledger/payouts`,
    ]);
    for (const call of calls) {
      const headers = new Headers(call.init?.headers);
      expect(headers.get("Authorization")).toBe(`Bearer ${TOKEN}`);
      expect(headers.get("Accept")).toBe("application/json");
      expect(call.init?.method).toBe("GET");
      expect(call.init?.redirect).toBe("error");
      expect(call.url).not.toContain(TOKEN);
    }
  });

  it("reports rejected credentials, unsupported routes, HTTP failures, and bad bodies", async () => {
    await expect(
      client(fakeFetch(() => respond({ code: "auth_required" }, 401)).fetchImpl).snapshot(),
    ).rejects.toMatchObject({ code: "payouts.auth", status: 401 });

    await expect(
      client(fakeFetch(() => respond({ code: "forbidden" }, 403)).fetchImpl).snapshot(),
    ).rejects.toMatchObject({ code: "payouts.auth" });

    await expect(
      client(fakeFetch(() => respond({ code: "not_found" }, 404)).fetchImpl).snapshot(),
    ).rejects.toMatchObject({ code: "payouts.unsupported" });

    await expect(
      client(fakeFetch(() => respond({ code: "internal" }, 500)).fetchImpl).snapshot(),
    ).rejects.toMatchObject({ code: "payouts.http", status: 500 });

    await expect(
      client(
        fakeFetch(() => new Response("<!doctype html>", { status: 200 })).fetchImpl,
      ).snapshot(),
    ).rejects.toMatchObject({ code: "payouts.invalid" });

    await expect(
      client(
        fakeFetch((path) =>
          path.endsWith("/balance") ? respond({ ...BALANCE, available: "1.5" }) : respond(BALANCE),
        ).fetchImpl,
      ).snapshot(),
    ).rejects.toMatchObject({ code: "payouts.invalid" });

    await expect(
      client(async () => {
        throw new Error("connection refused");
      }).snapshot(),
    ).rejects.toMatchObject({ code: "payouts.unreachable" });

    await expect(
      client(async () => {
        throw Object.assign(new Error("timed out"), { name: "TimeoutError" });
      }).snapshot(),
    ).rejects.toMatchObject({ code: "payouts.timeout" });
  });

  it("never includes the rig credential in an error message", async () => {
    try {
      await client(fakeFetch(() => respond({ code: "auth_required" }, 401)).fetchImpl).snapshot();
    } catch (error) {
      expect(error).toBeInstanceOf(PayoutsError);
      expect((error as PayoutsError).message).not.toContain(TOKEN);
      return;
    }
    throw new Error("expected the client to reject");
  });

  it("refuses to send without a rig credential", async () => {
    const { fetchImpl, calls } = ledgerFetch();
    await expect(client(fetchImpl, "  ").snapshot()).rejects.toMatchObject({
      code: "payouts.unconfigured",
    });
    expect(calls).toHaveLength(0);
  });
});

describe("payouts controller", () => {
  it("publishes loading, then the loaded ledger", async () => {
    const controller = new PayoutsController({
      client: client(ledgerFetch().fetchImpl),
    });
    const views: PayoutsView[] = [];
    controller.subscribe((view) => views.push(view));
    const pending = controller.refresh();
    expect(views[0]?.loading).toBe(true);
    expect(views[0]?.data).toBeNull();
    await pending;

    expect(controller.snapshot.loading).toBe(false);
    expect(controller.snapshot.error).toBeNull();
    expect(controller.snapshot.data?.balance).toEqual(BALANCE);
    expect(controller.snapshot.data?.credits).toHaveLength(1);
    expect(controller.snapshot.data?.payouts[0]?.txReference).toBe("tx-rig-http-42");
    expect(controller.snapshot.updatedAt).not.toBeNull();
    controller.stop();
  });

  it("keeps the last real ledger when a refresh fails", async () => {
    let failing = false;
    const live = ledgerFetch();
    const fetchImpl: FetchLike = async (url, init) =>
      failing ? respond({ code: "auth_required" }, 401) : live.fetchImpl(url, init);
    const controller = new PayoutsController({ client: client(fetchImpl) });
    await controller.refresh();
    expect(controller.snapshot.data?.balance.available).toBe("490");

    failing = true;
    await controller.refresh();
    expect(controller.snapshot.error?.code).toBe("payouts.auth");
    expect(controller.snapshot.data?.balance.paid).toBe("500");
    expect(controller.snapshot.loading).toBe(false);
    controller.stop();
  });

  it("ignores a response that lands after stop", async () => {
    const { promise: gate, resolve: release } = Promise.withResolvers<void>();
    const fetchImpl: FetchLike = async () => {
      await gate;
      return respond(BALANCE);
    };
    const controller = new PayoutsController({ client: client(fetchImpl) });
    const pending = controller.refresh();
    controller.stop();
    release();
    await pending;
    expect(controller.snapshot.data).toBeNull();
  });
});

describe("payouts error copy", () => {
  it("distinguishes credential, unavailable, timeout, and malformed states", () => {
    expect(payoutsErrorMessage(new PayoutsError("payouts.auth", "x"))).toContain(
      "rig credential rejected",
    );
    expect(payoutsErrorMessage(new PayoutsError("payouts.unsupported", "x"))).toContain(
      "no rig-scoped ledger endpoint",
    );
    expect(payoutsErrorMessage(new PayoutsError("payouts.timeout", "x"))).toContain("timed out");
    expect(payoutsErrorMessage(new PayoutsError("payouts.invalid", "x"))).toContain(
      "unexpected ledger response",
    );
    expect(payoutsErrorMessage(new PayoutsError("payouts.unreachable", "connect"))).toContain(
      "ledger unreachable",
    );
    expect(payoutsErrorMessage(new PayoutsError("payouts.unconfigured", "x"))).toContain(
      "no rig credential",
    );
  });
});
