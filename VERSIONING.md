# Versioning

The workspace uses a single shared version (`[workspace.package] version` in the
root `Cargo.toml`); all member crates inherit it via `version.workspace = true`.

## When to bump

- **Every behavioral change** bumps the version by at least a patch increment,
  in the commit that introduces the change. Behavioral changes include new or
  altered runtime behavior, protocol changes, new configuration, and new
  warnings or log outcomes that affect operation.
- **Non-behavioral changes** (comment updates, doc rewording, formatting,
  refactors without observable behavior change) do not require a bump.
- Bump the minor version for new features or compatible protocol extensions,
  and the major version for breaking protocol or interface changes, following
  Semantic Versioning.

## Release history

| Version | Change |
|---------|--------|
| 3.10.4  | audio-knife: confirm the `audio.drachtio.org` WebSocket subprotocol when a client requests it |
| 3.10.3  | TLS: aws-lc-rs as the process-wide rustls provider, for post-quantum key exchange |
| 3.10.2  | google-dialog: bill Gemini usage tokens without a modality as text (ADR 0007) |
| 3.10.1  | gemini-live: read Vertex AI `candidates` usage fields so Agent Platform response tokens are billed |
| 3.10.0  | google-dialog: Vertex AI auth-failure reporting and Agent Platform endpoint routing |
| 3.9.0   | google-dialog: Gemini 3.8 Live models and interaction semantics |
| 3.8.0   | google-transcribe: numerals support via digit-sequence class token (#99) |
| 3.8.1   | audio-knife: startup self-test warning for `GOOGLE_APPLICATION_CREDENTIALS` (#100) |
