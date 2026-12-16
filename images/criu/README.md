# AgentENV CRIU (4.3.1 fork)

`images/criu/build.sh` builds AgentENV's CRIU binary directly from
`https://github.com/nothiny/criu.git` (branch `agentenv`, rebased on upstream
CRIU `v4.3.1`), replacing the previous `v4.1.1` patch series and Linux 6.16
compatibility patch.

## Usage

```bash
images/criu/build.sh OUT_DIR
```

Optional environment variables:

- `CRIU_REPO` (default `https://github.com/nothiny/criu.git`)
- `CRIU_VERSION` (default `agentenv`, branch/tag/ref)
- `CRIU_BUILD_IMAGE` (default `debian:trixie`)

The output binary is written to `OUT_DIR/criu` and linked against Debian trixie
shared libraries.

## Included features

All features previously carried in `images/criu/patches/` are maintained on the
`agentenv` branch of `nothiny/criu`:

- `--share-pages`, `--share-pages-guard` (covering `MADV_DONTNEED`,
  `MADV_DONTNEED_LOCKED`, and `mremap` on x86-64, with automatic skip on
  `SECCOMP_MODE_STRICT`), `--share-pages-min-vma`, `--share-root-map`,
  `--share-lazy-root-map`, `--share-upper-map`, `--share-upper-map-min-pages`,
  `--share-madv-random`
- `--share-images-root`, `--share-stamp`, `--share-fill-holes`,
  `--share-fill-holes-parent`
- `criu merge-images -D DIR [--keep-root]`
- `--userns-base ID`
- `criu check --feature` probes (`network_lock_rpc_config`, `merge_images`,
  `merge_images_keep_root`)
- Upstream CRIU 4.3.1 fixes (including Linux 6.16 socket option compatibility
  and RPC `network-lock` config handling)
