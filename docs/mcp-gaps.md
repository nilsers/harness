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
  (stdio and Streamable HTTP).
- `tools/list` (paginated, with page cap) and `tools/call`.
- Tool results: text content, embedded resource text, `structuredContent`
  fallback (`src/mcp/client/calls.rs`).
- OAuth 2.1 PKCE sign-in for HTTP servers, with issuer validation.
- Client capabilities: empty object, both transports.

## Protocol era: harness is a legacy client today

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

Harness today: sends `protocolVersion` `2025-03-26` over HTTP
(`src/mcp/client/lifecycle.rs`) and `2024-11-05` over stdio
(`src/mcp/stdio.rs`), empty capabilities, no `_meta` on requests. A
modern-only server rejects harness outright.

Gap: harness cannot speak the modern protocol at all. Lowest-value path is
staying legacy where possible, but the version-negotiation loop below is
required for real coverage.

### Version negotiation and era detection

- New error codes: `-32020` HeaderMismatch, `-32021`
  MissingRequiredClientCapability (with `data.requiredCapabilities`), `-32022`
  UnsupportedProtocolVersion (with `data.supported` and `data.requested`).
- Client handles `-32022` by retrying with a mutually supported version.
- `server/discover` is a MUST for servers, MAY for clients. Era detection:
  stdio: probe with `server/discover`; HTTP: send a modern request, inspect
  the 400 body. Cache the era per server.
- Harness has no `server/discover` support and no retry loop.

Gap: no era detection, no version negotiation, no new error-code mapping in
`src/mcp/client/protocol.rs`.

## Multi round-trip requests (MRTR): replaces elicitation-as-inbound-request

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

Harness today: parses results as complete; an `input_required` result would be
treated as an empty successful call. No `resultType` handling anywhere.

Gap: MRTR retry loop for tool calls, plus `resultType` validation. This also
covers elicitation, which arrives only through MRTR now.

## Elicitation (via MRTR)

- Two modes, declared in per-request `clientCapabilities.elicitation`:
  - `form`: JSON-schema structured input. Response `action: accept` with
    `content`.
  - `url`: out-of-band interaction (auth, payment, secrets). Client shows the
    host and URL, gets consent, responds `action: "accept"`. The server alone
    decides completion via `requestState`; client should offer retry/cancel.
- Servers MUST NOT use form mode for sensitive data; MUST use url mode.
- Empty capabilities = form-only, back-compat.

Harness value: high for practical servers (OAuth-like consent, secrets). The
TUI approval flow covers form mode; url mode is a "consent to open" prompt
plus retry.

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

## Resources and Prompts: unchanged gaps

- Resources: `resources/list`, `resources/templates/list`, `resources/read`
  (paginated, subscriptions, `input_required` reads), icons, annotations.
  Harness: none.
- Prompts: `prompts/list`, `prompts/get`. Harness: none.
- Completion, ping, progress tokens (`_meta.progressToken` +
  `notifications/progress`), `notifications/cancelled`: none in harness.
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

1. Modern-era request envelope: `_meta` protocolVersion, clientCapabilities,
   clientInfo; handle `-32021`/`-32022` with retry; era detection via
   `server/discover` (stdio) and 400-body inspection (HTTP); cache era.
2. MRTR loop for `tools/call`: `resultType` parsing, form-mode elicitation
   via the TUI, url-mode consent prompt with retry/cancel.
3. Progress tokens for long tool calls.
4. Resources (list/read) as context.
5. `tools/list_changed` re-index; prompts (low effort once resources exist).
6. Tasks extension, if long-running tool jobs become a priority.

Items 1 and 2 are required to talk to modern servers at all. The rest is
feature coverage.
