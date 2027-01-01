import Foundation

final class SessionSocket: @unchecked Sendable {
    private let client: HarnessClient
    private let sessionID: String
    private var task: Task<Void, Never>?

    init(client: HarnessClient, sessionID: String) {
        self.client = client
        self.sessionID = sessionID
    }

    func stream(
        initialSeq: UInt64,
        onEvent: @escaping @MainActor @Sendable (ServerEnvelope) -> Void,
        onStateChange: @escaping @MainActor @Sendable (Bool) -> Void
    ) {
        stop()
        let client = self.client
        let sessionID = self.sessionID

        task = Task {
            var lastSeq = initialSeq
            var backoffNanos: UInt64 = 500_000_000
            let urlSession = URLSession(configuration: .default)
            let decoder = JSONDecoder()

            while !Task.isCancelled {
                guard let url = await client.webSocketURL(sessionID: sessionID, sinceSeq: lastSeq) else {
                    break
                }
                var req = URLRequest(url: url)
                req.setValue("Bearer \(client.token)", forHTTPHeaderField: "Authorization")

                let wsTask = urlSession.webSocketTask(with: req)
                wsTask.resume()
                await onStateChange(true)
                backoffNanos = 500_000_000

                var disconnected = false
                while !Task.isCancelled && !disconnected {
                    do {
                        let message = try await wsTask.receive()
                        let data: Data
                        switch message {
                        case .string(let text):
                            data = Data(text.utf8)
                        case .data(let raw):
                            data = raw
                        @unknown default:
                            continue
                        }
                        if let env = try? decoder.decode(ServerEnvelope.self, from: data) {
                            if env.seq > lastSeq {
                                lastSeq = env.seq
                            }
                            await onEvent(env)
                        }
                    } catch {
                        disconnected = true
                    }
                }

                wsTask.cancel(with: .goingAway, reason: nil)
                await onStateChange(false)
                if Task.isCancelled {
                    break
                }
                try? await Task.sleep(nanoseconds: backoffNanos)
                backoffNanos = min(backoffNanos * 2, 10_000_000_000)
            }
        }
    }

    func stop() {
        task?.cancel()
        task = nil
    }

    deinit {
        task?.cancel()
    }
}
