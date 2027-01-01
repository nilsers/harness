import Foundation

struct LiveToolExecution: Equatable, Identifiable, Sendable {
    let callId: String
    let kind: ToolRoute
    let command: String
    var output: String

    var id: String { callId }
}

@Observable
@MainActor
final class ChatViewModel {
    let sessionID: String
    let client: HarnessClient
    let availableProviders: [ProviderInfo]
    let availableModels: [ModelInfo]

    var title: String = "Session"
    var providerName: String?
    var baseUrl: String = ""
    var model: String = ""
    var workdir: String = ""
    var mode: ExecutionMode = .confirm
    var status: SessionStatus = .idle
    var reasoningEffort: ReasoningEffort?
    var supportedReasoningEfforts: [ReasoningEffort?] = [nil]
    var contextTokens: UInt64 = 0
    var contextWindow: UInt64 = 0
    var sessionCost: Double = 0
    var transcript: [TranscriptItem] = []
    var tasks: TaskList = .empty
    var decisions: [DecisionEntry] = []
    var pendingApprovals: [PendingApproval] = []
    var pendingElicitations: [PendingElicitation] = []

    var streamingContent: String = ""
    var streamingReasoning: String = ""
    var liveTool: LiveToolExecution?
    var isConnected: Bool = false
    var isLoading: Bool = false
    var errorMessage: String?

    var draftText: String = ""
    var pendingImages: [ImageAttachment] = []
    var isGoalMode: Bool = false

    private var latestSeq: UInt64 = 0
    private var socket: SessionSocket?

    init(
        sessionID: String,
        client: HarnessClient,
        availableProviders: [ProviderInfo] = [],
        availableModels: [ModelInfo] = []
    ) {
        self.sessionID = sessionID
        self.client = client
        self.availableProviders = availableProviders
        self.availableModels = availableModels
    }

    func start() async {
        await loadDetail()
        connectSocket()
    }

    func stop() {
        socket?.stop()
        socket = nil
    }

    func loadDetail() async {
        isLoading = true
        defer { isLoading = false }
        do {
            let detail = try await client.getSession(id: sessionID)
            apply(detail: detail)
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func apply(detail: SessionDetail) {
        title = detail.title
        providerName = detail.provider
        baseUrl = detail.baseUrl
        model = detail.model
        workdir = detail.workdir
        mode = detail.mode
        status = detail.status
        reasoningEffort = detail.reasoningEffort
        supportedReasoningEfforts = detail.supportedReasoningEfforts.isEmpty ? [nil] : detail.supportedReasoningEfforts
        contextTokens = detail.contextTokens
        contextWindow = detail.contextWindow
        sessionCost = detail.sessionCost
        transcript = detail.transcript
        tasks = detail.tasks
        decisions = detail.decisions
        pendingApprovals = detail.pendingApprovals
        pendingElicitations = detail.pendingElicitations
        latestSeq = detail.latestSeq
        if status == .idle {
            streamingContent = ""
            streamingReasoning = ""
            liveTool = nil
        }
    }

    private func connectSocket() {
        let sock = SessionSocket(client: client, sessionID: sessionID)
        socket = sock
        sock.stream(
            initialSeq: latestSeq,
            onEvent: { [weak self] env in
                self?.handle(envelope: env)
            },
            onStateChange: { [weak self] connected in
                self?.isConnected = connected
            }
        )
    }

    func handle(envelope: ServerEnvelope) {
        if envelope.seq > latestSeq {
            latestSeq = envelope.seq
        }
        switch envelope.event {
        case .thinking:
            status = .thinking
        case .assistantDelta(let delta):
            status = .streaming
            streamingContent.append(delta)
        case .reasoningDelta(let delta):
            status = .streaming
            streamingReasoning.append(delta)
        case .assistantMessageDone:
            flushStreaming()
        case .assistantMessage(let text):
            transcript.append(.assistant(text))
        case .approvalRequested(let approval):
            flushStreaming()
            status = .awaitingApproval
            if !pendingApprovals.contains(where: { $0.requestId == approval.requestId }) {
                pendingApprovals.append(approval)
            }
        case .approvalResolved(let requestId, _):
            pendingApprovals.removeAll { $0.requestId == requestId }
        case .elicitationRequested(let elicit):
            flushStreaming()
            status = .awaitingApproval
            if !pendingElicitations.contains(where: { $0.requestId == elicit.requestId }) {
                pendingElicitations.append(elicit)
            }
        case .elicitationResolved(let requestId):
            pendingElicitations.removeAll { $0.requestId == requestId }
        case .executing(let kind, let command, let callId):
            flushStreaming()
            status = .executing
            liveTool = LiveToolExecution(callId: callId, kind: kind, command: command, output: "")
        case .toolOutputChunk(let callId, let chunk):
            if liveTool?.callId == callId {
                liveTool?.output.append(chunk)
            }
        case .toolResult(let kind, let command, let callId, let output, let summary, let images):
            if liveTool?.callId == callId {
                liveTool = nil
            }
            transcript.append(.toolResult(kind: kind, command: command, output: output, summary: summary, images: images))
        case .toolDeclined(let kind, let command):
            transcript.append(.toolDeclined(kind: kind, command: command))
        case .toolBlockedInPlanMode(let kind, let command, let reason):
            transcript.append(.toolBlocked(kind: kind, command: command, reason: reason))
        case .toolBlockedByHook(let toolName, let reason):
            transcript.append(.toolBlockedByHook(toolName: toolName, reason: reason))
        case .usageUpdated:
            break
        case .contextUpdated(let tokens, let window, _):
            contextTokens = tokens
            contextWindow = window
        case .modeChanged(let newMode):
            mode = newMode
        case .tasksUpdated(let updated):
            tasks = updated
        case .decisionsUpdated(let entries):
            decisions = entries
        case .goalStarted:
            status = .goalRunning
        case .goalIteration:
            status = .goalRunning
        case .goalCompleted(let summary):
            flushStreaming()
            liveTool = nil
            status = .idle
            transcript.append(.system("Goal completed: \(summary)"))
        case .goalBlocked(let reason):
            flushStreaming()
            liveTool = nil
            status = .idle
            transcript.append(.error("Goal blocked: \(reason)"))
        case .contextCompacted(let before, let after):
            transcript.append(.compacted(before: before, after: after))
        case .turnFinished:
            flushStreaming()
            liveTool = nil
            status = .idle
        case .statusChanged(let newStatus):
            status = newStatus
        case .message(let text):
            transcript.append(.system(text))
        case .error(let msg):
            transcript.append(.error(msg))
        case .resyncRequired:
            Task { await loadDetail() }
        case .unknown:
            break
        }
    }

    private func flushStreaming() {
        if !streamingReasoning.isEmpty {
            transcript.append(.reasoning(text: streamingReasoning, durationMs: nil))
            streamingReasoning = ""
        }
        if !streamingContent.isEmpty {
            transcript.append(.assistant(streamingContent))
            streamingContent = ""
        }
    }

    func sendDraft() async {
        let text = draftText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty || !pendingImages.isEmpty else { return }
        let images = pendingImages
        draftText = ""
        pendingImages = []

        if images.isEmpty {
            transcript.append(.user(isGoalMode ? "[Goal] \(text)" : text))
        } else {
            transcript.append(.userWithImages(text: text, images: images))
        }

        do {
            if isGoalMode {
                try await client.startGoal(sessionID: sessionID, objective: text, images: images)
            } else {
                try await client.submitTurn(sessionID: sessionID, input: text, images: images)
            }
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func cancelActiveTurn() async {
        do {
            try await client.cancelSession(id: sessionID)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func replyApproval(_ approval: PendingApproval, decision: ApprovalDecision) async {
        do {
            try await client.replyApproval(sessionID: sessionID, requestID: approval.requestId, decision: decision)
            pendingApprovals.removeAll { $0.requestId == approval.requestId }
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func replyElicitation(_ elicit: PendingElicitation, action: String, text: String?) async {
        do {
            try await client.replyElicitation(sessionID: sessionID, requestID: elicit.requestId, action: action, text: text)
            pendingElicitations.removeAll { $0.requestId == elicit.requestId }
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func updateMode(_ newMode: ExecutionMode) async {
        do {
            let detail = try await client.updateSession(id: sessionID, mode: newMode)
            apply(detail: detail)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func updateProviderModel(provider: String?, model newModel: String) async {
        do {
            let detail = try await client.updateSession(id: sessionID, provider: provider, model: newModel)
            apply(detail: detail)
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func updateReasoningEffort(_ effort: ReasoningEffort?) async {
        do {
            let detail = try await client.updateSession(id: sessionID, reasoningEffort: .some(effort))
            apply(detail: detail)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func compact() async {
        _ = try? await client.compactSession(id: sessionID)
    }

    func uploadPhotoData(_ data: Data) async {
        do {
            let att = try await client.uploadImage(data: data)
            pendingImages.append(att)
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}
