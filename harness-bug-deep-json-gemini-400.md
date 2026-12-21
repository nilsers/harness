# [Bug] Deeply nested JSON MCP tool outputs permanently break Gemini sessions (400 INVALID_ARGUMENT)

## Environment
- **harness**: `1.18.0` (macOS, `aarch64`)
- **Model**: `gemini-4-neon` (via LiteLLM proxy)
- **Session ID**: `1797853950-4808`
- **Triggering tool**: `mcp_chronos-laser_execute_read_endpoint` (`ChronosExternalRulesAPI.GetItemTrees`)

## Summary
When an MCP tool returns raw, valid JSON nested ~36 levels deep (under the ~32 KB truncation limit), the next LLM request to Gemini via LiteLLM fails with HTTP `400 Bad Request` (`INVALID_ARGUMENT: "Request contains an invalid argument."`). Because the raw tool message stays in session history, the session is permanently bricked and every follow-up user prompt fails with the same `400`.

## Error Output
```text
API error (400 Bad Request): {"error":{"message":"b'{\\n  \"error\": {\\n    \"code\": 400,\\n    \"message\": \"Request contains an invalid argument.\",\\n    \"status\": \"INVALID_ARGUMENT\"\\n  }\\n}\\n'\n\nLiteLLM: model group 'gemini-4-neon' failed with the error above and no fallback model group was found for it, so the request was not retried on another model. ...","type":"invalid_request_error","param":null,"code":"400"}}
```

## Observed Behavior & Evidence
- Turns `messages[0..65]` succeeded (`190,378` prompt tokens).
- Turn `messages[66]` issued 4 tool calls (`messages[67..70]`).
- Immediately after those tool results, the next model call failed with `400 INVALID_ARGUMENT`.
- A later user message (`messages[71]`) failed immediately with the exact same `400 INVALID_ARGUMENT`.
- Inspection of `messages[66..70]` showed `messages[69]` as the sole structural outlier:
  - `4,130` bytes of raw valid JSON (`{"itemTrees":[...]}`), not truncated by harness.
  - **36 levels of JSON nesting** (`30` objects + `6` arrays) inside a `LOGIN_CALENDAR` protobuf-JSON payload (`itemTrees[1]...rewardTracks...UpgradeMaterial.objValue.values.count.intValue`).
  - Deepest valid-JSON tool output in earlier successful turns of this session: `15`.
  - Deepest valid-JSON tool output across 57 other saved sessions on `gemini-4-neon`: `16`.
- Ruled out by cross-session comparison on `gemini-4-neon`:
  - Prompt tokens (`190k` here vs `290k` succeeded)
  - Total payload size (`581 KB` here vs `885 KB` succeeded)
  - `__thought__` `tool_call_id` length (`2,935` chars here vs `27,136` succeeded)
  - Truncated tool outputs, `status: mcp_error`, non-ASCII text, UTF-8 validity, control characters, and tool-call pairing

## Likely Root Cause
- Harness stores MCP tool responses directly as `role: "tool"` message `content` without wrapping or framing.
- When `content` is valid JSON, LiteLLM's OpenAI-to-Gemini translator parses it and passes the JSON object directly as `functionResponse.response` (`google.protobuf.Struct`).
- Protobuf `Struct` / `Value` / `ListValue` expands each JSON object/array into 2–3 protobuf message levels (`36` JSON levels -> `77` levels without `MapEntry`, `107` with `MapEntry`), exceeding Google's protobuf/JSON recursion limits (`32` / `64` / `100`) and triggering Gemini's generic `400 INVALID_ARGUMENT`.
- Note: `messages[67]` also returned `GetItemTrees` JSON, but harness truncated it at `31.5 KB`, making it invalid JSON so LiteLLM fell back to wrapping it as a flat string `{"result": "..."}` (depth 1).

*(Not live-replayed against the proxy from this shell because API credentials are not exposed to subprocesses; easy to verify with a single `role: "tool"` message containing a 36-level nested JSON object.)*

## Suggested Fixes
1. **Prevent LiteLLM JSON-to-Struct expansion for deeply nested tool outputs**:
   - Wrap raw JSON tool outputs exceeding a safe nesting depth (e.g., > 16–20 levels) in a non-JSON text envelope or JSON-encoded string field (e.g., `{"output": "<json string>"}`) before sending, or always send MCP tool output with a plain-text header/envelope when targeting Gemini/LiteLLM.
2. **Make sessions recoverable on `400 INVALID_ARGUMENT`**:
   - Avoid leaving the session permanently wedged when a single tool output breaks the provider request (for example: allow `/undo` / dropping the last turn, or surface a hint when a tool result causes a persistent `400`).

## Minor Secondary Observation
- Each `400` failure was appended **twice** to `transcript` at the same timestamp (`transcript[81]` + `[82]`, and `[84]` + `[85]`). Same double-logging also appeared on SSE timeout errors in another session (`1797846387-c6d0`).
