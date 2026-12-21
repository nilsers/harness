# MCP Spec Coverage Gaps

Compared: `src/mcp/` against the MCP specification, revision `2026-07-28`
(pages fetched from `modelcontextprotocol.io/specification/2026-07-28`: basic,
server, client, patterns, extensions, versioning, transports, deprecations,
tools, resources, elicitation).

This replaces the prior comparison against revision `2025-06-18`. The new
revision changes the shape of several gaps: `initialize` becomes legacy,
server-initiated requests are replaced by multi round-trip requests (MRTR),
and Roots, Sampling, and Logging are deprecated.

## Implemented today

- `initialize` handshake and `notifications/initialized`, on both transports
  (stdio and Streamable HTTP), for legacy-era servers.
- Modern (2026-07-28) protocol era on both transports:
  - stdio probes `server/discover` before `initialize` and falls back to
    legacy initialize on timeout or unrecognized errors.
  - HTTP probes with a modern `tools/list` carrying the `_meta` envelope and
    reads `-32022` rejection bodies; an unrecognized 400 body falls back to
    the legacy handshake.
  - Modern-era servers get per-request `_meta` envelopes
    (`protocolVersion`, `clientInfo`, `clientCapabilities`) instead of an
    initialize handshake, plus `Mcp-Method`/`Mcp-Name`/`Mcp-Param-*` headers
    and `x-mcp-header` schema validation (invalid tools are dropped).
- Version negotiation: `-32022` retries with a mutually supported version
  (`data.supported`); `-32020` header mismatch re-issues the request after a
  fresh `tools/list`; HTTP `404` re-initializes the session.
- `tools/list` (paginated, with page cap) and `tools/call`.
- Tool results: text content, embedded resource text, `structuredContent`
  fallback (`src/mcp/client/calls.rs`).
- OAuth 2.1 PKCE sign-in for HTTP servers, with issuer validation.
- Client capabilities: `elicitation` form+url for modern era, empty object
  for legacy.

## Protocol era: implemented

The `2026-07-28` revision defines a "modern" stateless protocol alongside the
legacy handshake protocol.

- Legacy: `initialize` exchange, stateful session. Still valid.
- Modern: no handshake. Every request carries `_meta` fields:
  - `io.modelcontextprotocol/protocolVersion` (required)
  - `io.modelcontextprotocol/clientCapabilities` (required)
  - `io.modelcontextprotocol/clientInfo` (SHOULD)
  - Missing required fields: server rejects with `-32022` or `-32021`
    (HTTP 400).
- All results MAY carry `resultType`: `"complete"` or `"input_required"`.
  Absent field means `"complete"` for back-compat. Unknown value: invalid.
- Server responses SHOULD carry `io.modelcontextprotocol/serverInfo`.

Harness state (`src/mcp/client/metadata.rs`, `src/mcp/client/lifecycle.rs`):
sends the modern `_meta` envelope with `protocolVersion` `2026-07-28` after
era detection; legacy paths still send `2025-03-26` over HTTP and
`2024-11-05` over stdio. Era is detected per server and cached on the
connection.

### Version negotiation and era detection

- Error codes handled: `-32020` HeaderMismatch (re-issue after fresh
  `tools/list`), `-32022` UnsupportedProtocolVersion (retry with a version
  from `data.supported`), `-32021` surfaces as a protocol error.
- `server/discover` is a MUST for servers, MAY for clients. Era detection:
  stdio probes `server/discover`; HTTP sends a modern request and inspects
  the 400 body. Era is cached per connection.
- Remaining gap: no `-32021` `data.requiredCapabilities` handling (harness
  declares no capabilities beyond elicitation, so servers requiring more
  fail with a surfaced error rather than a capability upgrade).

## Multi round-trip requests (MRTR): implemented

Server-initiated requests (`elicitation/create` over the open session) are
gone in the modern protocol. The flow is now:

1. Client calls `tools/call` (or `resources/read`, `prompts/get`).
2. Server replies `resultType: "input_required"` with an `inputRequests` map
   and an opaque `requestState` token. Values are `ElicitRequest`,
   `CreateMessageRequest` (sampling, deprecated), or `ListRootsRequest`
   (roots, deprecated).
3. Client gathers input, retries the original request with a new JSON-RPC id,
   `inputResponses`, and the echoed `requestState`.
4. Server returns the final result or another `input_required`.

Harness state (`src/mcp/client/calls.rs`): the MRTR loop is implemented for
both transports, capped at `MAX_MRTR_ROUNDS = 4`; unknown `resultType`
values are invalid; deprecated `CreateMessageRequest`/`ListRootsRequest`
values are declined.

## Elicitation (via MRTR): implemented

- Two modes, declared in per-request `clientCapabilities.elicitation`:
  - `form`: JSON-schema structured input. Response `action: accept` with
    `content`.
  - `url`: out-of-band interaction (auth, payment, secrets). Client shows the
    host and URL, gets consent, responds `action: "accept"`. The server alone
    decides completion via `requestState`; client offers retry/cancel.
- Servers MUST NOT use form mode for sensitive data; MUST use url mode.
- Empty capabilities = form-only, back-compat.

Harness state: the TUI elicitation modal covers form mode (JSON input) and
url mode (consent prompt); headless mode auto-declines.

## Deprecated in `2026-07-28`: do not implement

- Roots (`roots/list`), Sampling (`sampling/createMessage`), Logging
  (`logging/setLevel`): deprecated, earliest removal `2027-07-28`. MRTR still
  carries `CreateMessageRequest`/`ListRootsRequest` values for compatibility;
  clients may decline them.
- Dynamic Client Registration: migrate to Client ID Metadata Documents.
  Harness uses static/PKCE flows today, so impact is limited to token
  endpoint discovery code (`src/mcp/oauth/`).
- `includeContext` thisServer/allServers, and the HTTP+SSE transport.

This removes the old gaps-doc items for sampling, roots, and logging. They
are no longer worth building.

## Tools: still-valid deltas

- `outputSchema` is optional; `structuredContent` may be any JSON value that
  conforms to it. Harness reads `structuredContent` but never validates.
- Tool `annotations` (hints like read-only/destructive): servers MUST NOT be
  trusted; treat as untrusted hints. Harness ignores them today.
- `notifications/tools/list_changed`: no live re-index; tool set refreshes per
  turn only.
- Stateful tools (server-side state via handles) are supported by the spec;
  no harness support needed unless a server requires handles across turns.
- `input_required` tool results: see MRTR above.

## Resources and Prompts: partial coverage

- Resources: `resources/list` (paginated, cached at connect, surfaced as
  system-prompt context) and `resources/read` (capped at 32 items / 16 KiB).
  Missing: `resources/templates/list`, subscriptions, `input_required` reads,
  icons, annotations.
- Prompts: `prompts/list` (cached at connect) and `prompts/get` with raw
  message passthrough.
- Progress tokens: modern-era stdio requests attach `_meta.progressToken`
  and log `notifications/progress`. Missing: HTTP progress tokens,
  `notifications/cancelled`, completion, ping.
- Non-text tool content: image and binary-resource content is summarized as
  omitted placeholders (`src/mcp/client/calls.rs`). Fine for a text-only
  agent; revisit if image support lands.

## Extensions

Opt-in, negotiated via `extensions` in `clientCapabilities`. Harness
implements none. Candidates by value:

- Tasks (`io.modelcontextprotocol/tasks`): async long-running operations,
  polling, durable handles. High value for a CLI agent that runs long jobs.
- Skills over MCP: server-published instructions. Overlaps harness's own
  skills concept; medium value.
- MCP Apps (`io.modelcontextprotocol/ui`): interactive UI. Low value for a
  terminal harness.
- Server Cards, Events, OAuth client-credentials: low value today.

## Icon security rules

Tools, prompts, resources, and implementations may carry `icons` arrays.
Spec rules: https or data URLs only, no credentials, same-origin for fetch,
size limits. Any icon rendering must validate. Harness does not render icons.

## Suggested order of work

Done: modern-era envelope + era detection + version negotiation, MRTR loop
with form/url elicitation, progress tokens (stdio), resources and prompts as
context, `tools/list_changed` re-index.

Remaining, by value:

1. `-32021` `data.requiredCapabilities` handling for servers that demand
   capabilities harness does not declare.
2. HTTP progress tokens and `notifications/cancelled`.
3. Resource subscriptions and `resources/templates/list`.
4. Tasks extension, if long-running tool jobs become a priority.
