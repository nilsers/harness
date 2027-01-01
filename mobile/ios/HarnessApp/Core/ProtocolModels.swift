import Foundation

// MARK: - Pairing

struct PairingPayload: Codable, Sendable {
    let v: Int
    let url: String
    let token: String
    let name: String
}

// MARK: - Enums

enum SessionStatus: String, Codable, Sendable {
    case idle
    case thinking
    case streaming
    case executing
    case awaitingApproval = "awaiting_approval"
    case goalRunning = "goal_running"

    var label: String {
        switch self {
        case .idle: "Idle"
        case .thinking: "Thinking"
        case .streaming: "Streaming"
        case .executing: "Running Tool"
        case .awaitingApproval: "Needs Approval"
        case .goalRunning: "Goal Running"
        }
    }

    var isActive: Bool {
        self != .idle
    }
}

enum ExecutionMode: String, Codable, CaseIterable, Identifiable, Sendable {
    case confirm
    case auto
    case plan
    case yolo

    var id: String { rawValue }

    var displayName: String {
        switch self {
        case .confirm: "Confirm"
        case .auto: "Auto"
        case .plan: "Plan"
        case .yolo: "Yolo"
        }
    }
}

enum ApprovalDecision: String, Codable, Sendable {
    case approve
    case decline
    case approveAll = "approve_all"
}

enum ReasoningEffort: String, Codable, CaseIterable, Identifiable, Sendable {
    case none
    case minimal
    case low
    case medium
    case high
    case xhigh

    var id: String { rawValue }
    var displayName: String {
        switch self {
        case .none: "None"
        case .minimal: "Minimal"
        case .low: "Low"
        case .medium: "Medium"
        case .high: "High"
        case .xhigh: "XHigh"
        }
    }
}

// MARK: - Tool & Image Models

enum ToolRoute: Codable, Equatable, Sendable {
    case builtin(String)
    case mcp(server: String, tool: String)
    case unknown(String)

    var displayName: String {
        switch self {
        case .builtin(let name): name
        case .mcp(let server, let tool): "\(server)/\(tool)"
        case .unknown(let raw): raw
        }
    }

    private enum CodingKeys: String, CodingKey {
        case Builtin
        case Mcp
    }

    private struct McpRoute: Codable {
        let server: String
        let tool: String
    }

    init(from decoder: Decoder) throws {
        if let single = try? decoder.singleValueContainer(),
           let raw = try? single.decode(String.self) {
            self = .builtin(raw)
            return
        }
        let container = try decoder.container(keyedBy: CodingKeys.self)
        if let builtin = try? container.decode(String.self, forKey: .Builtin) {
            self = .builtin(builtin)
        } else if let mcp = try? container.decode(McpRoute.self, forKey: .Mcp) {
            self = .mcp(server: mcp.server, tool: mcp.tool)
        } else {
            self = .unknown("tool")
        }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .builtin(let name):
            try container.encode(name, forKey: .Builtin)
        case .mcp(let server, let tool):
            try container.encode(McpRoute(server: server, tool: tool), forKey: .Mcp)
        case .unknown(let name):
            try container.encode(name, forKey: .Builtin)
        }
    }
}

struct ToolOutput: Codable, Equatable, Sendable {
    let stdout: String
    let stderr: String
    let exitCode: Int?
    let timedOut: Bool

    enum CodingKeys: String, CodingKey {
        case stdout
        case stderr
        case exitCode = "exit_code"
        case timedOut = "timed_out"
    }
}

struct ImageAttachment: Codable, Equatable, Identifiable, Sendable {
    let id: String
    let format: String
    let width: Int?
    let height: Int?
    let byteLen: Int
    let label: String
    let resizeNote: String?

    enum CodingKeys: String, CodingKey {
        case id
        case format
        case width
        case height
        case byteLen = "byte_len"
        case label
        case resizeNote = "resize_note"
    }
}

struct UsageStats: Codable, Equatable, Sendable {
    let promptTokens: UInt64
    let completionTokens: UInt64
    let totalTokens: UInt64

    enum CodingKeys: String, CodingKey {
        case promptTokens = "prompt_tokens"
        case completionTokens = "completion_tokens"
        case totalTokens = "total_tokens"
    }
}

// MARK: - Tasks & Decisions

enum TaskStatus: String, Codable, Sendable {
    case pending
    case inProgress = "in_progress"
    case done
    case blocked
}

struct TaskItem: Codable, Equatable, Identifiable, Sendable {
    let id: UInt64
    let title: String
    let status: TaskStatus
    let note: String?
}

struct TaskList: Codable, Equatable, Sendable {
    let items: [TaskItem]
    let nextId: UInt64?

    enum CodingKeys: String, CodingKey {
        case items
        case nextId = "next_id"
    }

    static let empty = TaskList(items: [], nextId: 1)
}

struct DecisionEntry: Codable, Equatable, Identifiable, Sendable {
    let id: String
    let context: String
    let decision: String
    let rationale: String?
}

// MARK: - Transcript Items

enum TranscriptItem: Codable, Equatable, Sendable {
    case user(String)
    case userWithImages(text: String, images: [ImageAttachment])
    case assistant(String)
    case reasoning(text: String, durationMs: UInt64?)
    case toolResult(kind: ToolRoute, command: String, output: ToolOutput, summary: String?, images: [ImageAttachment])
    case toolDeclined(kind: ToolRoute, command: String)
    case toolBlocked(kind: ToolRoute, command: String, reason: String)
    case toolBlockedByHook(toolName: String, reason: String)
    case compacted(before: Int, after: Int)
    case system(String)
    case error(String)

    private enum CodingKeys: String, CodingKey {
        case User, UserWithImages, Assistant, Reasoning, ToolResult
        case ToolDeclined, ToolBlocked, ToolBlockedByHook, Compacted, System, Error
    }

    private struct UserWithImagesBody: Codable {
        let text: String
        let images: [ImageAttachment]
    }
    private struct ReasoningBody: Codable {
        let text: String
        let duration_ms: UInt64?
    }
    private struct ToolResultBody: Codable {
        let kind: ToolRoute
        let command: String
        let output: ToolOutput
        let summary: String?
        let images: [ImageAttachment]?
    }
    private struct ToolDeclinedBody: Codable {
        let kind: ToolRoute
        let command: String
    }
    private struct ToolBlockedBody: Codable {
        let kind: ToolRoute
        let command: String
        let reason: String
    }
    private struct ToolBlockedByHookBody: Codable {
        let tool_name: String
        let reason: String
    }
    private struct CompactedBody: Codable {
        let before: Int
        let after: Int
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        if let v = try? c.decode(String.self, forKey: .User) {
            self = .user(v)
        } else if let v = try? c.decode(UserWithImagesBody.self, forKey: .UserWithImages) {
            self = .userWithImages(text: v.text, images: v.images)
        } else if let v = try? c.decode(String.self, forKey: .Assistant) {
            self = .assistant(v)
        } else if let v = try? c.decode(ReasoningBody.self, forKey: .Reasoning) {
            self = .reasoning(text: v.text, durationMs: v.duration_ms)
        } else if let v = try? c.decode(ToolResultBody.self, forKey: .ToolResult) {
            self = .toolResult(
                kind: v.kind,
                command: v.command,
                output: v.output,
                summary: v.summary,
                images: v.images ?? []
            )
        } else if let v = try? c.decode(ToolDeclinedBody.self, forKey: .ToolDeclined) {
            self = .toolDeclined(kind: v.kind, command: v.command)
        } else if let v = try? c.decode(ToolBlockedBody.self, forKey: .ToolBlocked) {
            self = .toolBlocked(kind: v.kind, command: v.command, reason: v.reason)
        } else if let v = try? c.decode(ToolBlockedByHookBody.self, forKey: .ToolBlockedByHook) {
            self = .toolBlockedByHook(toolName: v.tool_name, reason: v.reason)
        } else if let v = try? c.decode(CompactedBody.self, forKey: .Compacted) {
            self = .compacted(before: v.before, after: v.after)
        } else if let v = try? c.decode(String.self, forKey: .System) {
            self = .system(v)
        } else if let v = try? c.decode(String.self, forKey: .Error) {
            self = .error(v)
        } else {
            self = .system("[Unsupported transcript item]")
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .user(let s): try c.encode(s, forKey: .User)
        case .userWithImages(let t, let imgs):
            try c.encode(UserWithImagesBody(text: t, images: imgs), forKey: .UserWithImages)
        case .assistant(let s): try c.encode(s, forKey: .Assistant)
        case .reasoning(let t, let d):
            try c.encode(ReasoningBody(text: t, duration_ms: d), forKey: .Reasoning)
        case .toolResult(let k, let cmd, let out, let sum, let imgs):
            try c.encode(
                ToolResultBody(kind: k, command: cmd, output: out, summary: sum, images: imgs),
                forKey: .ToolResult
            )
        case .toolDeclined(let k, let cmd):
            try c.encode(ToolDeclinedBody(kind: k, command: cmd), forKey: .ToolDeclined)
        case .toolBlocked(let k, let cmd, let r):
            try c.encode(ToolBlockedBody(kind: k, command: cmd, reason: r), forKey: .ToolBlocked)
        case .toolBlockedByHook(let name, let r):
            try c.encode(ToolBlockedByHookBody(tool_name: name, reason: r), forKey: .ToolBlockedByHook)
        case .compacted(let b, let a):
            try c.encode(CompactedBody(before: b, after: a), forKey: .Compacted)
        case .system(let s): try c.encode(s, forKey: .System)
        case .error(let s): try c.encode(s, forKey: .Error)
        }
    }
}

// MARK: - Approvals & Elicitations

struct PendingApproval: Codable, Equatable, Identifiable, Sendable {
    let requestId: String
    let kind: ToolRoute
    let command: String
    let timeoutSecs: UInt64
    let warning: String?
    let background: UInt64?

    var id: String { requestId }

    enum CodingKeys: String, CodingKey {
        case requestId = "request_id"
        case kind
        case command
        case timeoutSecs = "timeout_secs"
        case warning
        case background
    }
}

struct ElicitRequestDTO: Codable, Equatable, Sendable {
    let kind: String
    let message: String?
    let url: String?
}

struct PendingElicitation: Codable, Equatable, Identifiable, Sendable {
    let requestId: String
    let server: String
    let tool: String
    let request: ElicitRequestDTO

    var id: String { requestId }

    enum CodingKeys: String, CodingKey {
        case requestId = "request_id"
        case server
        case tool
        case request
    }
}

// MARK: - REST DTOs

struct HealthResponse: Codable, Sendable {
    let status: String
    let version: String
    let protocolVersion: String
    let hostname: String

    enum CodingKeys: String, CodingKey {
        case status
        case version
        case protocolVersion = "protocol"
        case hostname
    }
}

struct WorkspaceEntry: Codable, Identifiable, Hashable, Sendable {
    let name: String
    let path: String
    let isGitRepo: Bool

    var id: String { path }

    enum CodingKeys: String, CodingKey {
        case name
        case path
        case isGitRepo = "is_git_repo"
    }
}

struct WorkspacesResponse: Codable, Sendable {
    let roots: [String]
    let workspaces: [WorkspaceEntry]
}

struct SessionSummary: Codable, Identifiable, Equatable, Sendable {
    let id: String
    let title: String
    let updatedAt: UInt64
    let model: String
    let workdir: String
    let messageCount: Int
    let totalTokens: UInt64
    let isLive: Bool
    let status: SessionStatus
    let pendingApprovals: Int

    enum CodingKeys: String, CodingKey {
        case id
        case title
        case updatedAt = "updated_at"
        case model
        case workdir
        case messageCount = "message_count"
        case totalTokens = "total_tokens"
        case isLive = "is_live"
        case status
        case pendingApprovals = "pending_approvals"
    }

    var workspaceName: String {
        URL(fileURLWithPath: workdir).lastPathComponent
    }
}

struct SessionsListResponse: Codable, Sendable {
    let sessions: [SessionSummary]
}

struct SessionDetail: Codable, Sendable {
    let id: String
    let title: String
    let createdAt: UInt64
    let updatedAt: UInt64
    let provider: String?
    let baseUrl: String
    let model: String
    let workdir: String
    let mode: ExecutionMode
    let status: SessionStatus
    let reasoningEffort: ReasoningEffort?
    let supportedReasoningEfforts: [ReasoningEffort?]
    let contextTokens: UInt64
    let contextWindow: UInt64
    let compactTokens: UInt64
    let sessionCost: Double
    let usage: UsageStats
    let transcript: [TranscriptItem]
    let tasks: TaskList
    let decisions: [DecisionEntry]
    let pendingApprovals: [PendingApproval]
    let pendingElicitations: [PendingElicitation]
    let latestSeq: UInt64

    enum CodingKeys: String, CodingKey {
        case id, title, provider, model, workdir, mode, status, usage, transcript, tasks, decisions
        case baseUrl = "base_url"
        case createdAt = "created_at"
        case updatedAt = "updated_at"
        case reasoningEffort = "reasoning_effort"
        case supportedReasoningEfforts = "supported_reasoning_efforts"
        case contextTokens = "context_tokens"
        case contextWindow = "context_window"
        case compactTokens = "compact_tokens"
        case sessionCost = "session_cost"
        case pendingApprovals = "pending_approvals"
        case pendingElicitations = "pending_elicitations"
        case latestSeq = "latest_seq"
    }
}

struct ModelInfo: Codable, Identifiable, Equatable, Sendable {
    let id: String
    let contextWindow: UInt64
    let compactTokens: UInt64
    let maxOutputBytes: Int

    enum CodingKeys: String, CodingKey {
        case id
        case contextWindow = "context_window"
        case compactTokens = "compact_tokens"
        case maxOutputBytes = "max_output_bytes"
    }
}

struct ModelsListResponse: Codable, Sendable {
    let models: [ModelInfo]
}

struct ProviderInfo: Codable, Identifiable, Equatable, Hashable, Sendable {
    let name: String
    let baseUrl: String
    let source: String
    let isMlx: Bool
    let isDefault: Bool
    let defaultModel: String?
    let hasCredentials: Bool

    var id: String { name }

    enum CodingKeys: String, CodingKey {
        case name, source
        case baseUrl = "base_url"
        case isMlx = "is_mlx"
        case isDefault = "is_default"
        case defaultModel = "default_model"
        case hasCredentials = "has_credentials"
    }
}

struct ProvidersListResponse: Codable, Sendable {
    let providers: [ProviderInfo]
}

struct ActionAckResponse: Codable, Sendable {
    let ok: Bool
}

// MARK: - WebSocket Envelopes

struct ServerEnvelope: Codable, Sendable {
    let seq: UInt64
    let tsMs: UInt64
    let event: ServerEvent

    enum CodingKeys: String, CodingKey {
        case seq
        case tsMs = "ts_ms"
        case event
    }
}

enum ServerEvent: Codable, Sendable {
    case thinking
    case assistantDelta(String)
    case reasoningDelta(String)
    case assistantMessageDone
    case assistantMessage(String)
    case approvalRequested(PendingApproval)
    case approvalResolved(requestId: String, decision: ApprovalDecision)
    case elicitationRequested(PendingElicitation)
    case elicitationResolved(requestId: String)
    case executing(kind: ToolRoute, command: String, callId: String)
    case toolOutputChunk(callId: String, chunk: String)
    case toolResult(kind: ToolRoute, command: String, callId: String, output: ToolOutput, summary: String?, images: [ImageAttachment])
    case toolDeclined(kind: ToolRoute, command: String)
    case toolBlockedInPlanMode(kind: ToolRoute, command: String, reason: String)
    case toolBlockedByHook(toolName: String, reason: String)
    case usageUpdated(UsageStats)
    case contextUpdated(contextTokens: UInt64, contextWindow: UInt64, compactTokens: UInt64)
    case modeChanged(ExecutionMode)
    case tasksUpdated(TaskList)
    case decisionsUpdated([DecisionEntry])
    case goalStarted(objective: String, maxIterations: Int?)
    case goalIteration(iteration: Int, maxIterations: Int?)
    case goalCompleted(summary: String)
    case goalBlocked(reason: String)
    case contextCompacted(before: Int, after: Int)
    case turnFinished
    case statusChanged(SessionStatus)
    case message(String)
    case error(String)
    case resyncRequired(latestSeq: UInt64)
    case unknown(String)

    private enum CodingKeys: String, CodingKey {
        case type, delta, text, kind, command, warning, background, server, tool, request
        case output, summary, images, reason, usage, mode, tasks, entries, objective
        case iteration, before, after, status, error
        case requestId = "request_id"
        case timeoutSecs = "timeout_secs"
        case decision
        case callId = "call_id"
        case chunk
        case toolName = "tool_name"
        case contextTokens = "context_tokens"
        case contextWindow = "context_window"
        case compactTokens = "compact_tokens"
        case maxIterations = "max_iterations"
        case latestSeq = "latest_seq"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let type = try c.decode(String.self, forKey: .type)
        switch type {
        case "thinking":
            self = .thinking
        case "assistant_delta":
            self = .assistantDelta(try c.decode(String.self, forKey: .delta))
        case "reasoning_delta":
            self = .reasoningDelta(try c.decode(String.self, forKey: .delta))
        case "assistant_message_done":
            self = .assistantMessageDone
        case "assistant_message":
            self = .assistantMessage(try c.decode(String.self, forKey: .text))
        case "approval_requested":
            self = .approvalRequested(
                PendingApproval(
                    requestId: try c.decode(String.self, forKey: .requestId),
                    kind: try c.decode(ToolRoute.self, forKey: .kind),
                    command: try c.decode(String.self, forKey: .command),
                    timeoutSecs: try c.decode(UInt64.self, forKey: .timeoutSecs),
                    warning: try c.decodeIfPresent(String.self, forKey: .warning),
                    background: try c.decodeIfPresent(UInt64.self, forKey: .background)
                )
            )
        case "approval_resolved":
            self = .approvalResolved(
                requestId: try c.decode(String.self, forKey: .requestId),
                decision: try c.decode(ApprovalDecision.self, forKey: .decision)
            )
        case "elicitation_requested":
            self = .elicitationRequested(
                PendingElicitation(
                    requestId: try c.decode(String.self, forKey: .requestId),
                    server: try c.decode(String.self, forKey: .server),
                    tool: try c.decode(String.self, forKey: .tool),
                    request: try c.decode(ElicitRequestDTO.self, forKey: .request)
                )
            )
        case "elicitation_resolved":
            self = .elicitationResolved(requestId: try c.decode(String.self, forKey: .requestId))
        case "executing":
            self = .executing(
                kind: try c.decode(ToolRoute.self, forKey: .kind),
                command: try c.decode(String.self, forKey: .command),
                callId: try c.decode(String.self, forKey: .callId)
            )
        case "tool_output_chunk":
            self = .toolOutputChunk(
                callId: try c.decode(String.self, forKey: .callId),
                chunk: try c.decode(String.self, forKey: .chunk)
            )
        case "tool_result":
            self = .toolResult(
                kind: try c.decode(ToolRoute.self, forKey: .kind),
                command: try c.decode(String.self, forKey: .command),
                callId: try c.decode(String.self, forKey: .callId),
                output: try c.decode(ToolOutput.self, forKey: .output),
                summary: try c.decodeIfPresent(String.self, forKey: .summary),
                images: (try? c.decode([ImageAttachment].self, forKey: .images)) ?? []
            )
        case "tool_declined":
            self = .toolDeclined(
                kind: try c.decode(ToolRoute.self, forKey: .kind),
                command: try c.decode(String.self, forKey: .command)
            )
        case "tool_blocked_in_plan_mode":
            self = .toolBlockedInPlanMode(
                kind: try c.decode(ToolRoute.self, forKey: .kind),
                command: try c.decode(String.self, forKey: .command),
                reason: try c.decode(String.self, forKey: .reason)
            )
        case "tool_blocked_by_hook":
            self = .toolBlockedByHook(
                toolName: try c.decode(String.self, forKey: .toolName),
                reason: try c.decode(String.self, forKey: .reason)
            )
        case "usage_updated":
            self = .usageUpdated(try c.decode(UsageStats.self, forKey: .usage))
        case "context_updated":
            self = .contextUpdated(
                contextTokens: try c.decode(UInt64.self, forKey: .contextTokens),
                contextWindow: try c.decode(UInt64.self, forKey: .contextWindow),
                compactTokens: try c.decode(UInt64.self, forKey: .compactTokens)
            )
        case "mode_changed":
            self = .modeChanged(try c.decode(ExecutionMode.self, forKey: .mode))
        case "tasks_updated":
            self = .tasksUpdated(try c.decode(TaskList.self, forKey: .tasks))
        case "decisions_updated":
            self = .decisionsUpdated(try c.decode([DecisionEntry].self, forKey: .entries))
        case "goal_started":
            self = .goalStarted(
                objective: try c.decode(String.self, forKey: .objective),
                maxIterations: try c.decodeIfPresent(Int.self, forKey: .maxIterations)
            )
        case "goal_iteration":
            self = .goalIteration(
                iteration: try c.decode(Int.self, forKey: .iteration),
                maxIterations: try c.decodeIfPresent(Int.self, forKey: .maxIterations)
            )
        case "goal_completed":
            self = .goalCompleted(summary: try c.decode(String.self, forKey: .summary))
        case "goal_blocked":
            self = .goalBlocked(reason: try c.decode(String.self, forKey: .reason))
        case "context_compacted":
            self = .contextCompacted(
                before: try c.decode(Int.self, forKey: .before),
                after: try c.decode(Int.self, forKey: .after)
            )
        case "turn_finished":
            self = .turnFinished
        case "status_changed":
            self = .statusChanged(try c.decode(SessionStatus.self, forKey: .status))
        case "message":
            self = .message(try c.decode(String.self, forKey: .text))
        case "error":
            self = .error(try c.decode(String.self, forKey: .error))
        case "resync_required":
            self = .resyncRequired(latestSeq: try c.decode(UInt64.self, forKey: .latestSeq))
        default:
            self = .unknown(type)
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .thinking: try c.encode("thinking", forKey: .type)
        case .assistantDelta(let d):
            try c.encode("assistant_delta", forKey: .type)
            try c.encode(d, forKey: .delta)
        case .turnFinished: try c.encode("turn_finished", forKey: .type)
        default: try c.encode("unknown", forKey: .type)
        }
    }
}
