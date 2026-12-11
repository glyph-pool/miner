# miner.pool.glyphq.org

Static installer entry point and release proxy. `install.sh` and `install.ps1`
are staged from the repository root by CI before deployment (`mkdir -p site/public && cp install.sh install.ps1 site/public/`). `/latest/download/*`,
`/download/v*/*` and `/download/<channel>/*` stream the matching GitHub release;
the public client never uses raw.githubusercontent.com.
