# Local dependency changes

Ferron imports the library sources, manifests and licenses needed for the build.
Upstream examples, benchmarks and integration tests are omitted. Directory module
roots use the equivalent Rust file layout. License text is unchanged apart from
trailing blank lines. The package versions identify the upstream bases.

| Directory | Source and changes |
| --- | --- |
| accesskit-unix, accesskit-atspi-common | [AccessKit](https://github.com/AccessKit/accesskit/tree/c88605b96d04431f9c3c792464a0f2f253480e94/platforms) 0.22.1 and 0.19.1 with the MIT license. Ferron maintains the [zbus 6 port](https://github.com/z-galaxy/zbus/blob/main/book/src/upgrading-to-6.md) against [AT-SPI](https://github.com/odilia-app/atspi/commit/b2204b720ce69fb1ee826fe803f95d9e1304531e). Connection tasks use the zbus runtime. Registration checks for a vacant interface and exchanges typed object references with the registry. Retire both local adapters together when upstream supports zbus 6 and the private registry test passes. |
| async-dispatcher | 0.1.2 uses futures-lite 2 for the existing executor and timeout operations. |
| zeromq | 0.7.0 uses async-net and async-fs for dispatcher TCP, Unix sockets and cleanup. The optional async-std runtime is separate from the dispatcher. |
| sqlx-sqlite | 0.8.6 links libsqlite3-sys 0.39 alongside sqlez. Trimmed whitespace in serialize.rs. |
| env_logger | 0.10.2 backports src/fmt/humantime.rs from 0.11.8 for Jiff timestamps. Updated filter paths and a lifetime, removed compiler-internal rustbuild attributes. |
| gh-workflow | [Zed fork](https://github.com/zed-industries/gh-workflow/tree/37f3c0575d379c218a9c455ee67585184e40d43f/crates/gh-workflow) uses yaml_serde and merge 0.2 with explicit overwrite_none semantics. The macro stays at the same revision. |
| merge_derive | 0.2.0 reports derive errors with syn instead of proc-macro-error2. License texts from merge 0.2.0 in the same project. |
| zed-reqwest | [Zed fork](https://github.com/zed-industries/reqwest/tree/33bc764aa15ff7b200bf7c93bd96e24878d53e14) keeps per-request redirects. src/tls.rs from reqwest 0.12.28 uses rustls-pki-types for PEM parsing. |
| gpui | [Upstream](https://github.com/zed-industries/gpui/tree/72729192efec27c9f1072f5fba3c272dc38ee2fa) with [Ferron patch](../ferron/gpui-1.33.patch). Both lockfiles update D-Bus and font dependencies. Skrifa checks character coverage and color glyph tables. cosmic-text revision 59089955e1c8698c6b83b2e6ab6ebceff825ff96 uses fontdb 0.24 with automatic paragraph direction. |

## Upstream crates.io archives

SHA-256 before modifications, as downloaded from static.crates.io.

```text
5c8bff43baa5b0ca8f8bcd7f9338f5d30fbd75236a2aa89130a7c5121a06d6ca  async-dispatcher-0.1.2.crate
4cd405aab171cb85d6735e5c8d9db038c17d3ca007a4d2c25f337935c3d90580  env_logger-0.10.2.crate
13c863f0904021b108aa8b2f55046443e6b1ebde8fd4a15c399893aae4fa069f  env_logger-0.11.8.crate
56e520ba58faea3487f75df198b1d079644ec226ea3b0507d002c6fa4b8cf93a  merge-0.2.0.crate
5c8f8ce6efff81cbc83caf4af0905c46e58cb46892f63ad3835e81b47eaf7968  merge_derive-0.2.0.crate
eddd3ca559203180a307f12d114c268abf583f59b03cb906fd0b3ff8646c1147  reqwest-0.12.28.crate
c2d12fe70b2c1b4401038055f90f151b78208de1f9f89a7dbfd41587a10c3eea  sqlx-sqlite-0.8.6.crate
55b31ad37d1aad854ddc8c4f16b637259ce95f757f6c32f05447279c68ed9e2a  zeromq-0.7.0.crate
```
