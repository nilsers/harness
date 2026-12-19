# MCP Spec Coverage Gaps

Compared: `src/mcp/` against the official MCP schema, revision `2025-06-18`
(`schema/2025-06-18/schema.json` from the `modelcontextprotocol/specification`
repo, downloaded and inspected).

Status: harness implements the tools slice plus lifecycle. Everything below is
measured against the schema, not memory.

## Implemented today

- `initialize` and `notifications/initialized` on both transports (stdio and
  Streamable HTTP).
- `tools/list` (paginated, with page cap) and `tools/call`.
- OAuth 2.1 PKCE sign-in for HTTP servers.
- Server-to-client requests: none. There is no inbound request dispatch; a
  server that sends a request gets no reply.
- Client capabilities: empty object (`src/mcp/client/lifecycle.rs`, both
  transports).

## Missing: server features

Harness is the client. Each row lists the spec methods and the harness value.

| Feature | Spec methods | Value |
|---|---|---|
| Resources | `resources/list`, `resources/templates/list`, `resources/read`, `subscribe`/`unsubscribe`, `notifications/resources/updated`, `notifications/resources/list_changed` | High. Files, DB schemas, and docs as first-class context. Fits existing output bounds and spill rules. |
| Prompts | `prompts/list`, `prompts/get` | Medium. Server-supplied prompt templates; could surface through `/` commands or skills-style injection. |
| Elicitation | `elicitation/create` | Medium-high. Server asks the user for structured input mid-tool-call. Reuses the existing `RequestApproval` channel and TUI prompt. |
| Sampling | `sampling/createMessage` | Low-medium. Server asks harness to run an LLM turn. Needs provider and policy decisions. Do last. |
| Roots | `roots/list`, `notifications/roots/list_changed` | Low. Only useful with sampling or multi-root workflows. Announce empty or skip. |
| Logging | `logging/setLevel`, `notifications/message` | Low. Server logs forwarded into the existing bounded debug buffer. |
| Completion | `completion/complete` | Low. Argument autocomplete inside form UIs. |

### Elicitation wire shape (verified in schema)

Request `elicitation/create` params: `message` (string) and `requestedSchema`
(flat JSON Schema object: top-level properties only, no nesting, no arrays;
property types restricted to string, number, boolean, enum).

Response: `action` of `accept`, `decline`, or `cancel`; `content` map of
string/integer/boolean values, present only on `accept`.

The client must advertise `elicitation` in `capabilities` at `initialize`;
servers should not send requests otherwise.

## Missing: protocol hygiene

These apply to the transports harness already uses.

- `ping`: no keepalive. A hung server is detected only by per-request timeout.
- `notifications/cancelled`: no way to cancel an in-flight `tools/call`
  (for example, user presses Esc mid-call).
- Progress tokens (`_meta.progressToken`, `notifications/progress`): long tool
  calls give the user no feedback.
- `notifications/tools/list_changed` and the other `*/list_changed`
  notifications: no live tool re-index; the tool set refreshes only per turn.
- Tool annotations (`ToolAnnotations`: `readOnlyHint`, `destructiveHint`,
  `idempotentHint`, `openWorldHint`): servers advertise safety hints; harness
  ignores them and relies only on its own `requires_approval`/`read_only`
  config flags.
- `modelPreferences` and `modelHint`: informational model suggestions from
  servers. Optional.
- Rich content blocks: `image` (base64) and `audio` result content,
  `EmbeddedResource`, `ResourceLink`. Verify the result parser keeps or drops
  non-text blocks deliberately, not silently.
- `structuredContent` and tool `outputSchema` (revision `2025-06-18`): if a
  server returns structured output, harness may discard it.

## Recommended order

1. **Inbound request handler skeleton.** The root fix. Elicitation, sampling,
   roots, and server-initiated `ping` all route through one dispatch point that
   does not exist yet. Build it once, with cancel and timeout policy baked in.
   Unknown server requests must get a JSON-RPC method-not-found error, not a
   silent drop, so servers fail fast.
2. **Protocol hygiene on the skeleton.** `ping`, `notifications/cancelled`,
   progress tokens.
3. **Resources.** Biggest user-visible payoff.
4. **Elicitation.** Rides the skeleton plus the approval channel.
5. **Tool annotations.** Small and independent; improves safety defaults.
6. Prompts, logging, completion, sampling, roots: only when a real server
   needs them.

Scope caution: the spec is large. Most users need tools, resources, and
elicitation. Stop after steps 1-3 and 5 unless demand appears.
