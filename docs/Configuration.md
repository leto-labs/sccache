# Available Configuration Options

## file

```toml
# If specified, wait this long for the server to start up.
server_startup_timeout_ms = 10000

# Optional server-side JSON Lines log for Rust cache misses. Use an absolute path.
miss_explain = "/home/leovigna/.cache/sccache/explain/misses.jsonl"

# Cache incremental Rust compiles: "off", "cache", "cache-no-bypass", or "cache-plain".
rust_incremental = "off"

# Codegen on first-build misses in either incremental cache mode.
rust_incremental_first_build = "plain"

# Cargo environment hashing for Rust: "semantic" or "all".
rust_hash_cargo_env = "semantic"

# Cumulative Rust target caching stages: "off", "check", "proc-macro", "tests", "all".
rust_cache_linked = "off"

# Skip storing linked Rust outputs when their uncompressed size exceeds this limit.
rust_cache_linked_max_entry_bytes = 268435456

# Remove stale Rust incremental sessions after this many days. Set 0 to disable.
incremental_prune_days = 7

# Base directories to strip from source paths during cache key
# computation.
#
# Similar to ccache's CCACHE_BASEDIR, but supports multiple paths.
#
# 'basedirs' enables cache hits across different absolute root
# paths when compiling the same source code, such as between
# parallel checkouts of the same project, Git worktrees, or different
# users in a shared environment.
# When multiple matching paths are provided, the longest prefix
# is used.
#
# Path matching is case-insensitive on Windows and case-sensitive on other OSes.
#
# Applies to the preprocessed source and to the compiler arguments
# alike, so that a flag naming the tree, such as
# -ffile-prefix-map=/home/user/project=., does not tie the cache
# entry to one checkout. In an argument only the places expected to
# spell a pathname are considered: the whole argument, the value of
# an =-separated option, and the value glued to a short option.
#
# For Rust, also applies to the working directory, the CARGO_*
# variables and the variables read with env!, such as OUT_DIR.
#
# For how basedirs interact with preprocessor cache mode, see
# docs/Local.md.
#
# Example:
#   basedir = ["/home/user/project"] results in the path prefix rewrite:
#   "/home/user/project/src/main.c" -> "src/main.c"
basedirs = ["/home/user/project"]
# basedirs = ["/home/user/project", "/home/user/workspace"]

[server]
# Seconds to finish established connections and cache writes after shutdown.
shutdown_drain_secs = 10
# Whether clients automatically start a server when needed.
autostart = true
# Seconds a compile waits for a managed server when autostart is false.
connect_wait_secs = 30
# Maximum total bytes in raw client-side store requests in flight.
put_raw_max_in_flight_bytes = 1073741824
# Refuse `--stop-server` and other shutdown requests from clients; only a signal stops the server.
allow_client_shutdown = true
# Swap the daemon's private jobserver pipe on Linux after killed compilers leak tokens:
# "stall,idle" (default), "stall", or "off".
jobserver_swap = "stall,idle"
# Optional host `fifo:` jobserver path (such as a `leto-jobserver` FUSE stream
# mount) handed to compiler children while daemon admission uses an in-process
# semaphore instead of a private pipe.
# jobserver_fifo = "/run/user/1000/build-jobserver"

[dist]
# where to find the scheduler
scheduler_url = "http://1.2.3.4:10600"
# a set of prepackaged toolchains
toolchains = []
# the maximum size of the toolchain cache in bytes
toolchain_cache_size = 5368709120
cache_dir = "/home/user/.cache/sccache-dist-client"

[dist.auth]
type = "token"
token = "secrettoken"

# Multi-level cache configuration
# Define cache levels in order (fast to slow).
# Each level must be separately configured below.
# See docs/MultiLevel.md for details.
[cache.multilevel]
chain = ["disk", "redis", "s3"]
write_error_policy = "l0"  # Optional: ignore, l0 (default), or all

#[cache.azure]
# Name of container (required)
container = "my_container_name"
# Optional string to prepend to each blob storage key
key_prefix = ""
# Shared-key auth: Azure Storage connection string (see
# <https://docs.azure.cn/en-us/storage/common/storage-configure-connection-string>).
# Mutually exclusive with the Microsoft Entra ID (passwordless) fields below.
connection_string = "BlobEndpoint=https://example.blob.core.windows.net/;SharedAccessSignature=..."
# Microsoft Entra ID (passwordless) auth — set ONE of these instead of a
# connection string; credentials are read from the ambient AZURE_* environment.
# See docs/Azure.md.
# storage_account = "mystorageacct"                         # endpoint synthesized as https://{account}.blob.core.windows.net
# endpoint = "https://mystorageacct.blob.core.usgovcloudapi.net"  # full endpoint (sovereign clouds / custom DNS); https only (http for loopback)
# NOTE: an [cache.azure] block with a container but no auth source errors at startup.

[cache.disk]
dir = "/tmp/.cache/sccache"
size = 7516192768 # 7 GiBytes
# Enable reflink hits for a standalone Linux disk cache. See docs/Local.md.
reflink = false

# See the local docs on more explanations about this mode
[cache.disk.preprocessor_cache_mode]
# Whether to use the preprocessor cache mode
use_preprocessor_cache_mode = true
# Whether to use file times to check for changes
file_stat_matches = true
# Whether to also use ctime (file status change) time to check for changes
use_ctime_for_stat = true
# Whether to ignore `__TIME__` when caching
ignore_time_macros = false
# Whether to skip (meaning not cache, only hash) system headers
skip_system_headers = false
# Whether hash the current working directory
hash_working_directory = true

[cache.gcs]
# optional oauth url
oauth_url = "..."
# optional deprecated url
deprecated_url = "..."
rw_mode = "READ_ONLY"
# rw_mode = "READ_WRITE"
cred_path = "/psst/secret/cred"
bucket = "bucket"
key_prefix = "prefix"

[cache.gha]
url = "http://localhost"
token = "secret"
cache_to = "sccache-latest"
cache_from = "sccache-"

[cache.memcached]
# Deprecated alias for `endpoint`
# url = "127.0.0.1:11211"
endpoint = "tcp://127.0.0.1:11211"
# Username and password for authentication
username = "user"
password = "passwd"
# Entry expiration time in seconds. Default is 86400 (24 hours)
expiration = 3600
key_prefix = "/custom/prefix/if/need"

[cache.redis]
# Deprecated, use `endpoint` instead
url = "redis://user:passwd@1.2.3.4:6379/?db=1"
## Refer to the `opendal` documentation for more information about Redis endpoint
# Single-node endpoint. Mutually exclusive with `cluster_endpoints`
endpoint = "redis://127.0.0.1:6379"
# Multiple-node list of endpoints (cluster mode). Mutually exclusive with `endpoint`
cluster_endpoints = "redis://10.0.0.1:6379,redis://10.0.0.2:6379"
username = "user"
password = "passwd"
# Database number to use. Default is 0
db = 1
# Entry expiration time in seconds. Default is 0 (never expire)
expiration = 3600
key_prefix = "/custom/prefix/if/need"
# Optional positive IO deadline in seconds, including connection-pool acquisition.
# Unset preserves the Redis backend's existing timeouts.
# io_timeout_secs = 2

[cache.s3]
bucket = "name"
endpoint = "s3-us-east-1.amazonaws.com"
use_ssl = true
key_prefix = "s3prefix"
# SSE-S3 with an S3-managed key (AES256).
server_side_encryption = false
# SSE-KMS with the AWS-managed KMS key (aws/s3).
server_side_encryption_aws_kms = false
# SSE-KMS with a customer-managed KMS key (takes precedence when set).
# server_side_encryption_kms_key_id = "arn:aws:kms:us-east-1:111:key/abc"

[cache.webdav]
endpoint = "http://192.168.10.42:80/some/webdav.php"
key_prefix = "/custom/webdav/subfolder/if/need"
# Basic HTTP authentication credentials.
username = "alice"
password = "secret12"
# Mutually exclusive with username & password. Bearer token value
token = "token123"
# Skip PROPFIND/MKCOL calls before writes, for servers that don't support them
disable_create_dir = false

[cache.oss]
bucket = "name"
endpoint = "oss-us-east-1.aliyuncs.com"
key_prefix = "ossprefix"
no_credentials = true

[cache.cos]
bucket = "name"
endpoint = "cos.na-siliconvalley.myqcloud.com"
key_prefix = "cosprefix"
```

sccache looks for its configuration file at the path indicated by env variable `SCCACHE_CONF`.

If no such env variable is set, sccache looks at default locations as below:
- Linux: `~/.config/sccache/config`
- macOS: `~/Library/Application Support/Mozilla.sccache/config`
- Windows: `%APPDATA%\Mozilla\sccache\config\config`

The latest `cache.XXX` entries may be found here: https://github.com/mozilla/sccache/blob/ffe3070f77ef3301c8ff718316e4ab017ec83042/src/config.rs#L300.

## env

Whatever is set by a file based configuration, it is overruled by the env
configuration variables

Note that some env variables may need sccache server restart to take effect.

### misc

* `SCCACHE_ALLOW_CORE_DUMPS` to enable core dumps by the server
* `SCCACHE_ALLOW_INCREMENTAL=cache` in a compile's environment enables incremental caching when the server mode is `off`.
* `SCCACHE_RUST_INCREMENTAL` overrides the server's `rust_incremental` setting. Values are `off` (default), `cache`, `cache-no-bypass`, and `cache-plain`. Restart the server to change modes; setting `SCCACHE_RUST_INCREMENTAL=cache-plain` in a compile's environment also selects `cache-plain` per compile whenever incremental caching is active on the server. See [incremental compilation](Rust.md#incremental-compilation).
* `SCCACHE_RUST_INCREMENTAL_FIRST_BUILD` overrides the server's `rust_incremental_first_build` setting. Values are `plain` (default) and `incremental`. Restart the server to change the setting. See [incremental compilation](Rust.md#incremental-compilation).
* `SCCACHE_RUST_HASH_CARGO_ENV` overrides the server's `rust_hash_cargo_env` setting. Values are `semantic` (default) and `all`. Restart the server to change the setting. See [Cargo environment variables](Rust.md#cargo-environment-variables).
* `SCCACHE_RUST_CACHE_LINKED` overrides the server's `rust_cache_linked` setting. Values are `off` (default), `check`, `proc-macro`, `tests`, and `all`. Restart the server to change the setting. See [Rust caching](Rust.md#caching-test-binary-and-proc-macro-targets).
* `SCCACHE_RUST_CACHE_LINKED_MAX_ENTRY` overrides the server's `rust_cache_linked_max_entry_bytes` setting in bytes. The default is 256 MiB. Restart the server to change the setting.
* `SCCACHE_INCREMENTAL_PRUNE_DAYS` overrides `incremental_prune_days`. The default is 7 days. Set `0` to disable. The server reads this setting at startup. The local incremental fast path reads the client's setting. See [incremental compilation](Rust.md#incremental-compilation).
* `SCCACHE_MISS_EXPLAIN` overrides the top-level `miss_explain` setting. Use an absolute path to a JSON Lines file. sccache creates the parent directory if needed and does not expand `~` or `%h`. An empty value disables the log. The log is disabled by default. Restart the server to change it. See [explaining cross-worktree misses](Rust.md#explain-cross-worktree-cache-misses).
* `SCCACHE_SHUTDOWN_DRAIN_SECS` overrides `server.shutdown_drain_secs`. The server closes its listener and waits up to this many seconds for established connections and cache writes. It logs the remaining connection count at info level every 10 seconds. The default is 10 seconds. Set `0` to skip the wait. The server reads this setting at startup.
* `SCCACHE_SERVER_AUTOSTART` overrides `server.autostart`. Set `0` (or `false` / `off`) to disable automatic server startup. The default is enabled. An explicit `--start-server` still starts a server.
* `SCCACHE_SERVER_CONNECT_WAIT_SECS` overrides `server.connect_wait_secs`. With autostart disabled, compile clients retry for up to this many seconds, then warn and run the compiler locally. The default is 30 seconds. Set `0` for a single connection attempt.
* `SCCACHE_SERVER_PUT_RAW_MAX_IN_FLIGHT_BYTES` overrides `server.put_raw_max_in_flight_bytes`. The daemon reads this setting at startup. See [raw IPC stores](Local.md#reflink-cache-hits).
* `SCCACHE_SERVER_ALLOW_CLIENT_SHUTDOWN` overrides `server.allow_client_shutdown`. With `false`, the server refuses `--stop-server` and other shutdown requests from clients, logs a warning and returns an error to the client; SIGTERM (for example from systemd) still drains and stops it. Set it on shared servers that a service manager runs. The default is `true`. The server reads this setting at startup.
* `SCCACHE_SERVER_JOBSERVER_SWAP` overrides `server.jobserver_swap`. Controls when the daemon replaces a depleted private jobserver pipe on Linux: `stall,idle` (default; swap after a 120 s hard stall with no compiles running, or after 10 min idle with at least a quarter of tokens missing), `stall` (hard stall only), or `off`. The server reads this setting at startup.
* `SCCACHE_SERVER_JOBSERVER_FIFO` overrides `server.jobserver_fifo`. Must be an absolute UTF-8 path without whitespace (empty clears the file setting). When set, the daemon bounds concurrent compiles with an in-process semaphore instead of a private jobserver pipe and forwards `--jobserver-auth=fifo:<path>` to compiler children that request jobserver sharing (unless the caller already passed a `fifo:` jobserver). Because daemon admission never acquires from the host FIFO, `cargo` holding a host token cannot deadlock against `sccache`. The server reads this setting at startup.
* `SCCACHE_CONF` configuration file path
* `SCCACHE_BASEDIRS` base directory (or directories) to strip from paths for cache key computation. This is similar to ccache's `CCACHE_BASEDIR` and enables cache hits across different absolute paths when compiling the same source code. Multiple directories can be separated by `;` on Windows hosts and by `:` on any other operating system. When multiple directories are specified, the longest matching prefix is used. Path matching is **case-insensitive** on Windows and **case-sensitive** on other operating systems. Environment variable takes precedence over file configuration. Only absolute paths are supported; relative paths, or a value that is not valid UTF-8, will cause an error and prevent the server from start. The variable is also read from the environment of each compile, where it takes precedence over both for that compile: an empty value turns base directories off, and a relative path or a value that is not valid UTF-8 is ignored with a warning.
* `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS` comma-separated names of variables that a Rust crate reads with `env!` or `option_env!` whose values are hashed without stripping `SCCACHE_BASEDIRS`, e.g. `CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH`. Read from the environment of each compile; empty or not valid UTF-8 means none. Names are case-insensitive on Windows. See [Rust caveats](Rust.md)
* `SCCACHE_BASEDIRS_REMAP_PATHS` set to `true`, `on`, or `1` in the environment of a Rust compile to keep the basedirs out of its outputs with `--remap-path-prefix`. See [Rust caveats](Rust.md)
* `SCCACHE_CACHED_CONF`
* `SCCACHE_DIST_CLIENT_CACHE_DIR` distributed toolchain cache directory; overrides `[dist].cache_dir` from the configuration file.
* `SCCACHE_IDLE_TIMEOUT` how long the local daemon process waits for more client requests before exiting, in seconds. Set to `0` to run sccache permanently
* `SCCACHE_STARTUP_NOTIFY` specify a path to a socket which will be used for server completion notification
* `SCCACHE_MAX_FRAME_LENGTH` maximum IPC frame size in bytes. The default is 8 MiB, or 128 MiB when the daemon writes raw objects. With the `proc-macro`, `tests`, or `all` stage, the default also accommodates the configured entry cap plus 16 MiB for framing and the manifest, up to the protocol limit.
* `SCCACHE_NO_DAEMON` set to `1` to disable putting the server to the background
* `SCCACHE_CLIENT_SIDE` set to `1` to run the compile in the client process and use the daemon only as a gateway to the cache storage (see [the architecture doc](Architecture.md#client-side-mode-sccache_client_side)). This is the recommended mode and is expected to become the only supported configuration in the future. Ignored when `SCCACHE_LOG` or distributed compilation is in use.
  Set it to `required` to keep compilation in the client even when the daemon has miss diagnostics enabled, for example when the caller enforces a memory cap. This value rejects `SCCACHE_LOG` and distributed compilation.
* `SCCACHE_CACHE_READ_TIMEOUT_SECS` how long, in seconds, a cache lookup may take before sccache gives up on it and compiles locally. Defaults to `60`. A lower value helps when the storage backend is slow or unresponsive rather than failing outright, for example in CI.
* `SCCACHE_SKIP_CACHE_CHECK` set to `true`, `on`, or `1` to skip remote cache capability checks. The configured backend `rw_mode` is used without reading or writing `.sccache_check`. The user is responsible for ensuring that the cache is reachable and grants the configured access.
* `SCCACHE_CACHE_MULTIARCH` set (to any value, even `0`) to enable caching of builds with several different `-arch` flags, which are not cached by default. See [the caching doc](Caching.md#cc-compiler).
* `SCCACHE_CACHE_ZSTD_LEVEL` to set zstd compression level of cache. the range is `1-22` and default is `3`.
  - For example, in `10`, it have about 0.9x size with about 1.6x time than default `3` (tested with compiling sccache code)
  - This option will only applied to newly compressed cache and don't affect existing cache.
  - If you want to be apply to all cache, you should reset cache and make new cache.
* `SCCACHE_LOG_MILLIS` when set (to any value), enables millisecond precision timestamps in log output instead of the default second precision.
* `SCCACHE_ERROR_LOG` path to a file where sccache will log errors
* `SCCACHE_LOG` log level, accepting standard env_logger values, see [env_logger documentation](https://docs.rs/env_logger/latest/env_logger/#enabling-logging) for details

### cache configs

#### multi-level cache

Multi-level caching enables hierarchical cache storage with automatic backfill. See the [Multi-Level Cache documentation](MultiLevel.md) for detailed information.

* `SCCACHE_MULTILEVEL_CHAIN` comma-separated list of cache backend names to use in hierarchy (e.g., `disk,redis,s3`)
  - Order matters: left-to-right is fast-to-slow (L0, L1, L2, ...)
  - Valid names: `disk`, `redis`, `memcached`, `s3`, `gcs`, `azure`, `gha`, `webdav`, `oss`, `cos`
  - Each level must be separately configured with its own environment variables
  - If not set, sccache uses single-level mode (legacy behavior)
* `SCCACHE_MULTILEVEL_WRITE_ERROR_POLICY` controls error handling on cache writes (default: `l0`)
  - `ignore` - never fail on write errors, log warnings only (most permissive)
  - `l0` - fail only if L0 (first level) write fails (default, balances reliability and performance)
  - `all` - fail if any read-write level fails (most strict)
  - Read-only levels are always skipped and never cause failures

**Basic example**:
```bash
export SCCACHE_MULTILEVEL_CHAIN="disk,redis,s3"
export SCCACHE_DIR="/tmp/cache"              # for disk level
export SCCACHE_REDIS_ENDPOINT="redis://..."  # for redis level
export SCCACHE_BUCKET="my-bucket"            # for s3 level
```

**Write policy examples**:
```bash
# Default: Fail only if disk write fails
export SCCACHE_MULTILEVEL_WRITE_ERROR_POLICY="l0"

# Best effort: Never fail on cache writes
export SCCACHE_MULTILEVEL_WRITE_ERROR_POLICY="ignore"

# Strict: Fail if any level write fails
export SCCACHE_MULTILEVEL_WRITE_ERROR_POLICY="all"
```

#### disk (local)

* `SCCACHE_DIR` local on disk artifact cache directory
* `SCCACHE_CACHE_SIZE` maximum size of the local on disk cache i.e. `2G` - default is 10G
* `SCCACHE_DISK_REFLINK` enable reflink cache hits on supported Linux filesystems (default: `false`)
* `SCCACHE_DIRECT` enable/disable preprocessor caching (see [the local doc](Local.md))
* `SCCACHE_LOCAL_RW_MODE` the mode that the cache will operate in (`READ_ONLY` or `READ_WRITE`)

#### s3 compatible

* `SCCACHE_BUCKET` s3 bucket to be used
* `SCCACHE_ENDPOINT` s3 endpoint
* `SCCACHE_REGION` s3 region, required if using AWS S3
* `SCCACHE_S3_USE_SSL` s3 endpoint requires TLS, set this to `true`
* `SCCACHE_S3_KEY_PREFIX` s3 key prefix (optional)
* `SCCACHE_S3_RW_MODE` allows to use s3 backend in read-only mode if set to `READ_ONLY`

The endpoint used then becomes `${SCCACHE_BUCKET}.s3-{SCCACHE_REGION}.amazonaws.com`.
If you are not using the default endpoint and `SCCACHE_REGION` is undefined, it
will default to `us-east-1`.

#### cloudflare r2

* `SCCACHE_BUCKET` is the name of your R2 bucket.
* `SCCACHE_ENDPOINT` must follow the format of `https://<ACCOUNT_ID>.r2.cloudflarestorage.com`. Note that the `https://` must be included. Your account ID can be found [here](https://developers.cloudflare.com/fundamentals/get-started/basic-tasks/find-account-and-zone-ids/).
* `SCCACHE_REGION` should be set to `auto`.
* `SCCACHE_S3_KEY_PREFIX` s3 key prefix (optional).

#### redis

* `SCCACHE_REDIS` full redis url, including auth and access token/passwd (deprecated).
* `SCCACHE_REDIS_ENDPOINT` redis url without auth and access token/passwd - single node configuration.
* `SCCACHE_REDIS_CLUSTER_ENDPOINTS` redis cluster urls, separated by comma - shared cluster configuration.
* `SCCACHE_REDIS_USERNAME` redis username (optional).
* `SCCACHE_REDIS_PASSWORD` redis password (optional).
* `SCCACHE_REDIS_DB` redis database (optional, default is 0).
* `SCCACHE_REDIS_EXPIRATION` / `SCCACHE_REDIS_TTL` ttl for redis cache, don't set for default behavior.
* `SCCACHE_REDIS_KEY_PREFIX` key prefix (optional).
* `SCCACHE_REDIS_IO_TIMEOUT_SECS` optional positive integer deadline in seconds for Redis read/write IO, including connection-pool acquisition. Unset preserves existing backend timeouts; see [Redis.md](Redis.md).
* `SCCACHE_REDIS_RW_MODE` allows to use redis backend in read-only mode if set to `READ_ONLY`

The full url appears then as `redis://user:passwd@1.2.3.4:6379/?db=1`.

#### memcached

* `SCCACHE_MEMCACHED` is a deprecated alias for `SCCACHE_MEMCACHED_ENDPOINT`.
* `SCCACHE_MEMCACHED_ENDPOINT` memcached url.
* `SCCACHE_MEMCACHED_USERNAME` memcached username (optional).
* `SCCACHE_MEMCACHED_PASSWORD` memcached password (optional).
* `SCCACHE_MEMCACHED_EXPIRATION` ttl for memcached cache, don't set for default behavior.
* `SCCACHE_MEMCACHED_KEY_PREFIX` key prefix (optional).
* `SCCACHE_MEMCACHED_RW_MODE` allows to use memcached backend in read-only mode if set to `READ_ONLY`

#### gcs

* `SCCACHE_GCS_BUCKET`
* `SCCACHE_GCS_CREDENTIALS_URL`
* `SCCACHE_GCS_KEY_PATH`
* `SCCACHE_GCS_RW_MODE`

#### azure

* `SCCACHE_AZURE_BLOB_CONTAINER`
* `SCCACHE_AZURE_CONNECTION_STRING` shared-key connection string. Mutually exclusive with the Entra ID variables below.
* `SCCACHE_AZURE_STORAGE_ACCOUNT` storage account name for Microsoft Entra ID (passwordless) auth; the endpoint `https://{account}.blob.core.windows.net` is synthesized.
* `SCCACHE_AZURE_ENDPOINT` full blob endpoint override for Entra ID auth (sovereign clouds, custom DNS); must be `https` (plain `http` only for a loopback host); takes precedence over `SCCACHE_AZURE_STORAGE_ACCOUNT`.
* `SCCACHE_AZURE_KEY_PREFIX`
* `SCCACHE_AZURE_RW_MODE`

When using Entra ID, credentials are read from the ambient `AZURE_*` environment (`AZURE_TENANT_ID` / `AZURE_CLIENT_ID` / `AZURE_CLIENT_SECRET` for a service principal, `AZURE_FEDERATED_TOKEN_FILE` for workload identity, or IMDS for a managed identity). See [Azure.md](Azure.md).

#### gha

* `SCCACHE_GHA_CACHE_URL` / `ACTIONS_RESULTS_URL` GitHub Actions cache API URL
* `SCCACHE_GHA_RUNTIME_TOKEN` / `ACTIONS_RUNTIME_TOKEN` GitHub Actions access token
* `SCCACHE_GHA_CACHE_TO` cache key to write
* `SCCACHE_GHA_CACHE_FROM` comma separated list of cache keys to read from
* `SCCACHE_GHA_RW_MODE` allows to use GHA cache backend in read-only mode if set to `READ_ONLY`

#### webdav

* `SCCACHE_WEBDAV_ENDPOINT` a webdav service endpoint to store cache, such as `http://127.0.0.1:8080/my/webdav.php`.
* `SCCACHE_WEBDAV_KEY_PREFIX` specify the key prefix (subfolder) of cache (optional).
* `SCCACHE_WEBDAV_USERNAME` a username to authenticate with webdav service (optional).
* `SCCACHE_WEBDAV_PASSWORD` a password to authenticate with webdav service (optional).
* `SCCACHE_WEBDAV_TOKEN` a token to authenticate with webdav service (optional) - may be used instead of login & password.
* `SCCACHE_WEBDAV_RW_MODE` allows to use webdav backend in read-only mode if set to `READ_ONLY`
* `SCCACHE_WEBDAV_DISABLE_CREATE_DIR` skip PROPFIND/MKCOL calls before writes, for servers that don't support them (optional).

#### OSS

* `SCCACHE_OSS_BUCKET`
* `SCCACHE_OSS_ENDPOINT`
* `SCCACHE_OSS_KEY_PREFIX`
* `ALIBABA_CLOUD_ACCESS_KEY_ID`
* `ALIBABA_CLOUD_ACCESS_KEY_SECRET`
* `SCCACHE_OSS_NO_CREDENTIALS`
* `SCCACHE_OSS_RW_MODE`

#### Tencent Cloud Object Storage (COS)

* `SCCACHE_COS_BUCKET`
* `SCCACHE_COS_ENDPOINT`
* `SCCACHE_COS_KEY_PREFIX`
* `TENCENTCLOUD_SECRET_ID`
* `TENCENTCLOUD_SECRET_KEY`
* `SCCACHE_COS_RW_MODE`
