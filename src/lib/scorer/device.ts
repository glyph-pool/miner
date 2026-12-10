/**
 * Device selection is intentionally explicit. The miner never infers a device
 * from the host: `cpu` requests the CPU backend, `gpu` requests GPU only, and
 * `auto` requests CPU|GPU. The scorer library validates the request against
 * `glyph_scorer_capabilities()` and fails closed when a requested device is
 * absent, so an operator asking for GPU on a CPU-only build gets a typed
 * `scorer.backend_unavailable` state instead of silently scored CPU work.
 */
export const DEVICE_MODES = ["cpu", "gpu", "auto"] as const;

export type DeviceMode = (typeof DEVICE_MODES)[number];

export function isDeviceMode(value: string): value is DeviceMode {
  return (DEVICE_MODES as readonly string[]).includes(value);
}

/** Matches GLYPH_SCORER_BACKEND_CPU in the scorer C ABI. */
export const SCORER_BACKEND_CPU = 1;
/** Matches GLYPH_SCORER_BACKEND_GPU in the scorer C ABI. */
export const SCORER_BACKEND_GPU = 2;

/** The device mask requested for a configuration mode. */
export function deviceRequestMask(device: DeviceMode): number {
  switch (device) {
    case "cpu":
      return SCORER_BACKEND_CPU;
    case "gpu":
      return SCORER_BACKEND_GPU;
    case "auto":
      return SCORER_BACKEND_CPU | SCORER_BACKEND_GPU;
  }
}
