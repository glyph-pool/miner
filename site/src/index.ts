/**
 * Branded miner entry point.
 *
 * Install scripts are static assets. Release manifests and assets are streamed
 * from the matching GitHub release so clients never depend on raw GitHub URLs.
 */
interface Env {
  ASSETS: Fetcher;
}

const RELEASES = "https://github.com/glyph-pool/miner/releases";
const DOWNLOAD_PAGE = "https://pool.glyphq.org/download";

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response("method not allowed", { status: 405 });
    }
    if (url.pathname === "/" || url.pathname === "/download") {
      return Response.redirect(DOWNLOAD_PAGE, 302);
    }
    if (url.pathname.startsWith("/latest/download/") || url.pathname.startsWith("/download/")) {
      const upstream = await fetch(`${RELEASES}${url.pathname}${url.search}`, {
        method: request.method,
        headers: { "User-Agent": "glyph-pool-miner-site" },
        redirect: "follow",
      });
      const headers = new Headers(upstream.headers);
      headers.delete("set-cookie");
      headers.set("x-glyph-release", "github");
      if (url.pathname.endsWith("/manifest.json") && upstream.ok && request.method === "GET") {
        const manifest = (await upstream.json()) as Record<string, unknown>;
        const rewrite = (value: unknown): void => {
          if (Array.isArray(value)) {
            for (const item of value) rewrite(item);
            return;
          }
          if (value === null || typeof value !== "object") return;
          const record = value as Record<string, unknown>;
          const release = "https://github.com/glyph-pool/miner/releases/download/";
          if (typeof record.url === "string" && record.url.startsWith(release)) {
            record.url = `https://miner.pool.glyphq.org/download/${record.url.slice(release.length)}`;
          }
          for (const child of Object.values(record)) rewrite(child);
        };
        rewrite(manifest);
        headers.set("content-type", "application/json; charset=utf-8");
        headers.delete("content-length");
        return new Response(JSON.stringify(manifest), { status: 200, headers });
      }
      return new Response(upstream.body, {
        status: upstream.status,
        statusText: upstream.statusText,
        headers,
      });
    }
    return env.ASSETS.fetch(request);
  },
} satisfies ExportedHandler<Env>;
