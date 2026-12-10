import { type PayoutsClient, type PayoutsData, PayoutsError } from "./client";

export interface PayoutsView {
  data: PayoutsData | null;
  error: PayoutsError | null;
  loading: boolean;
  updatedAt: number | null;
}

export interface PayoutsControllerOptions {
  client: PayoutsClient;
}

/**
 * Owns the pool-ledger read lifecycle for the TUI: one request batch at a
 * time, stale data retained after a failed refresh, and no updates after stop.
 */
export class PayoutsController {
  private readonly client: PayoutsClient;
  private readonly listeners = new Set<(view: PayoutsView) => void>();
  private view: PayoutsView = { data: null, error: null, loading: false, updatedAt: null };
  private generation = 0;
  private stopped = false;

  constructor(options: PayoutsControllerOptions) {
    this.client = options.client;
  }

  get snapshot(): PayoutsView {
    return this.view;
  }

  subscribe(listener: (view: PayoutsView) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private emit(): void {
    for (const listener of this.listeners) listener(this.view);
  }

  refresh(): Promise<void> {
    if (this.stopped) return Promise.resolve();
    const generation = ++this.generation;
    this.view = { ...this.view, loading: true };
    this.emit();
    return this.client
      .snapshot()
      .then((data) => {
        if (this.stopped || generation !== this.generation) return;
        this.view = { data, error: null, loading: false, updatedAt: Date.now() };
        this.emit();
      })
      .catch((reason: unknown) => {
        if (this.stopped || generation !== this.generation) return;
        this.view = {
          ...this.view,
          loading: false,
          error:
            reason instanceof PayoutsError
              ? reason
              : new PayoutsError(
                  "payouts.invalid",
                  reason instanceof Error ? reason.message : String(reason),
                ),
        };
        this.emit();
      });
  }

  stop(): void {
    this.stopped = true;
    this.generation += 1;
    this.listeners.clear();
  }
}
