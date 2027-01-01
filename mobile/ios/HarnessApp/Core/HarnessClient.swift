import Foundation

enum HarnessAPIError: LocalizedError, Sendable {
    case invalidURL
    case unauthorized
    case serverError(status: Int, message: String)
    case decodingError(String)

    var errorDescription: String? {
        switch self {
        case .invalidURL:
            "Invalid server URL."
        case .unauthorized:
            "Authentication failed. Re-pair with `harness serve pair`."
        case .serverError(let status, let message):
            "Server error (\(status)): \(message)"
        case .decodingError(let msg):
            "Failed to decode server response: \(msg)"
        }
    }
}

actor HarnessClient {
    let baseURL: URL
    let token: String
    private let session: URLSession
    private let decoder = JSONDecoder()
    private let encoder = JSONEncoder()
    private var attachmentCache: [String: Data] = [:]

    init(credentials: ServerCredentials) throws {
        guard let url = credentials.normalizedBaseURL else {
            throw HarnessAPIError.invalidURL
        }
        self.baseURL = url
        self.token = credentials.token
        let config = URLSessionConfiguration.default
        config.timeoutIntervalForRequest = 30
        config.waitsForConnectivity = true
        self.session = URLSession(configuration: config)
    }

    func health() async throws -> HealthResponse {
        try await request(path: "/v1/health", method: "GET", authed: false)
    }

    func listWorkspaces() async throws -> WorkspacesResponse {
        try await request(path: "/v1/workspaces", method: "GET")
    }

    func listProviders() async throws -> [ProviderInfo] {
        let res: ProvidersListResponse = try await request(path: "/v1/providers", method: "GET")
        return res.providers
    }

    func listModels(provider: String? = nil) async throws -> [ModelInfo] {
        let path: String
        if let provider, !provider.isEmpty,
           let encoded = provider.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) {
            path = "/v1/models?provider=\(encoded)"
        } else {
            path = "/v1/models"
        }
        let res: ModelsListResponse = try await request(path: path, method: "GET")
        return res.models
    }

    func listSessions() async throws -> [SessionSummary] {
        let res: SessionsListResponse = try await request(path: "/v1/sessions", method: "GET")
        return res.sessions
    }

    func createSession(
        workdir: String?,
        provider: String? = nil,
        model: String?,
        mode: ExecutionMode?
    ) async throws -> SessionDetail {
        struct Body: Encodable {
            let workdir: String?
            let provider: String?
            let model: String?
            let mode: ExecutionMode?
        }
        return try await request(
            path: "/v1/sessions",
            method: "POST",
            body: Body(workdir: workdir, provider: provider, model: model, mode: mode)
        )
    }

    func getSession(id: String) async throws -> SessionDetail {
        try await request(path: "/v1/sessions/\(id)", method: "GET")
    }

    func updateSession(
        id: String,
        title: String? = nil,
        provider: String? = nil,
        model: String? = nil,
        mode: ExecutionMode? = nil,
        reasoningEffort: ReasoningEffort?? = nil
    ) async throws -> SessionDetail {
        struct Body: Encodable {
            let title: String?
            let provider: String?
            let model: String?
            let mode: ExecutionMode?
            let reasoning_effort: ReasoningEffort??
        }
        return try await request(
            path: "/v1/sessions/\(id)",
            method: "PATCH",
            body: Body(
                title: title,
                provider: provider,
                model: model,
                mode: mode,
                reasoning_effort: reasoningEffort
            )
        )
    }

    func deleteSession(id: String) async throws {
        let _: ActionAckResponse = try await request(path: "/v1/sessions/\(id)", method: "DELETE")
    }

    func submitTurn(sessionID: String, input: String, images: [ImageAttachment]) async throws {
        struct Body: Encodable {
            let input: String
            let images: [ImageAttachment]
        }
        let _: ActionAckResponse = try await request(
            path: "/v1/sessions/\(sessionID)/turns",
            method: "POST",
            body: Body(input: input, images: images)
        )
    }

    func startGoal(
        sessionID: String,
        objective: String,
        images: [ImageAttachment],
        verifyCode: String? = nil,
        maxIterations: Int? = nil
    ) async throws {
        struct Body: Encodable {
            let objective: String
            let images: [ImageAttachment]
            let verify_code: String?
            let max_iterations: Int?
        }
        let _: ActionAckResponse = try await request(
            path: "/v1/sessions/\(sessionID)/goal",
            method: "POST",
            body: Body(
                objective: objective,
                images: images,
                verify_code: verifyCode,
                max_iterations: maxIterations
            )
        )
    }

    func cancelSession(id: String) async throws {
        let _: ActionAckResponse = try await request(path: "/v1/sessions/\(id)/cancel", method: "POST")
    }

    func compactSession(id: String) async throws -> Bool {
        let res: ActionAckResponse = try await request(path: "/v1/sessions/\(id)/compact", method: "POST")
        return res.ok
    }

    func replyApproval(sessionID: String, requestID: String, decision: ApprovalDecision) async throws {
        struct Body: Encodable {
            let decision: ApprovalDecision
        }
        let _: ActionAckResponse = try await request(
            path: "/v1/sessions/\(sessionID)/approvals/\(requestID)",
            method: "POST",
            body: Body(decision: decision)
        )
    }

    func replyElicitation(sessionID: String, requestID: String, action: String, text: String? = nil) async throws {
        var replyObj: [String: Any] = ["action": action]
        if action == "accept", let text {
            replyObj["content"] = ["value": text]
        } else if action == "decline" {
            replyObj["content"] = text ?? "Declined from iOS"
        }
        let data = try JSONSerialization.data(withJSONObject: ["reply": replyObj])
        let _: ActionAckResponse = try await requestRawBody(
            path: "/v1/sessions/\(sessionID)/elicitations/\(requestID)",
            method: "POST",
            rawBody: data,
            contentType: "application/json"
        )
    }

    func uploadImage(data: Data, filename: String = "photo.jpg", mimeType: String = "image/jpeg") async throws -> ImageAttachment {
        let boundary = "HarnessBoundary-\(UUID().uuidString)"
        var body = Data()
        body.append("--\(boundary)\r\n".data(using: .utf8) ?? Data())
        body.append("Content-Disposition: form-data; name=\"file\"; filename=\"\(filename)\"\r\n".data(using: .utf8) ?? Data())
        body.append("Content-Type: \(mimeType)\r\n\r\n".data(using: .utf8) ?? Data())
        body.append(data)
        body.append("\r\n--\(boundary)--\r\n".data(using: .utf8) ?? Data())

        return try await requestRawBody(
            path: "/v1/attachments",
            method: "POST",
            rawBody: body,
            contentType: "multipart/form-data; boundary=\(boundary)"
        )
    }

    func fetchAttachment(id: String, format: String? = nil) async throws -> Data {
        if let cached = attachmentCache[id] {
            return cached
        }
        let path: String
        if let format, !format.isEmpty {
            path = "/v1/attachments/\(id)?format=\(format)"
        } else {
            path = "/v1/attachments/\(id)"
        }
        guard let url = URL(string: path, relativeTo: baseURL) else {
            throw HarnessAPIError.invalidURL
        }
        var req = URLRequest(url: url)
        req.httpMethod = "GET"
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")

        let (data, response) = try await session.data(for: req)
        guard let http = response as? HTTPURLResponse else {
            throw HarnessAPIError.serverError(status: 0, message: "Non-HTTP response")
        }
        if http.statusCode == 401 {
            throw HarnessAPIError.unauthorized
        }
        guard (200...299).contains(http.statusCode) else {
            throw HarnessAPIError.serverError(status: http.statusCode, message: "Failed to load image")
        }
        attachmentCache[id] = data
        return data
    }

    func registerDevice(token: String, sandbox: Bool, deviceName: String?) async throws {
        struct Body: Encodable {
            let device_token: String
            let sandbox: Bool
            let device_name: String?
        }
        let _: ActionAckResponse = try await request(
            path: "/v1/devices",
            method: "POST",
            body: Body(device_token: token, sandbox: sandbox, device_name: deviceName)
        )
    }

    func webSocketURL(sessionID: String, sinceSeq: UInt64?) -> URL? {
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else {
            return nil
        }
        components.scheme = (components.scheme == "https") ? "wss" : "ws"
        components.path = "/v1/sessions/\(sessionID)/ws"
        if let sinceSeq {
            components.queryItems = [URLQueryItem(name: "since_seq", value: String(sinceSeq))]
        }
        return components.url
    }

    private func request<T: Decodable>(
        path: String,
        method: String,
        authed: Bool = true
    ) async throws -> T {
        try await requestRawBody(path: path, method: method, rawBody: nil, contentType: nil, authed: authed)
    }

    private func request<T: Decodable, B: Encodable>(
        path: String,
        method: String,
        body: B,
        authed: Bool = true
    ) async throws -> T {
        let raw = try encoder.encode(body)
        return try await requestRawBody(
            path: path,
            method: method,
            rawBody: raw,
            contentType: "application/json",
            authed: authed
        )
    }

    private func requestRawBody<T: Decodable>(
        path: String,
        method: String,
        rawBody: Data?,
        contentType: String?,
        authed: Bool = true
    ) async throws -> T {
        guard let url = URL(string: path, relativeTo: baseURL) else {
            throw HarnessAPIError.invalidURL
        }
        var req = URLRequest(url: url)
        req.httpMethod = method
        if authed {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        if let contentType {
            req.setValue(contentType, forHTTPHeaderField: "Content-Type")
        }
        req.httpBody = rawBody

        let (data, response) = try await session.data(for: req)
        guard let http = response as? HTTPURLResponse else {
            throw HarnessAPIError.serverError(status: 0, message: "Non-HTTP response")
        }
        if http.statusCode == 401 {
            throw HarnessAPIError.unauthorized
        }
        guard (200...299).contains(http.statusCode) else {
            let msg = (try? JSONDecoder().decode([String: String].self, from: data))?["error"]
                ?? String(data: data, encoding: .utf8)
                ?? "Unknown error"
            throw HarnessAPIError.serverError(status: http.statusCode, message: msg)
        }
        do {
            return try decoder.decode(T.self, from: data)
        } catch {
            throw HarnessAPIError.decodingError(error.localizedDescription)
        }
    }
}
