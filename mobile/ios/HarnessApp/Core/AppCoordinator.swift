import Foundation
import UIKit
import UserNotifications

@Observable
@MainActor
final class AppCoordinator {
    var credentials: ServerCredentials?
    var client: HarnessClient?
    var sessions: [SessionSummary] = []
    var workspaces: [WorkspaceEntry] = []
    var providers: [ProviderInfo] = []
    var models: [ModelInfo] = []
    var selectedSessionID: String?
    var isLoading = false
    var errorMessage: String?
    var serverHostname: String = ""

    private var pendingAPNsToken: String?

    func bootstrap() async {
        if let saved = KeychainStore.load() {
            await connect(with: saved, persist: false)
        }
    }

    func pair(with credentials: ServerCredentials) async throws {
        let testClient = try HarnessClient(credentials: credentials)
        let health = try await testClient.health()
        // Validate auth token by listing sessions
        let initialSessions = try await testClient.listSessions()
        try KeychainStore.save(credentials)
        self.credentials = credentials
        self.client = testClient
        self.serverHostname = health.hostname
        self.sessions = initialSessions
        self.errorMessage = nil
        requestPushPermissions()
        await refreshAuxiliaryData()
        await syncPendingDeviceToken()
    }

    func connect(with credentials: ServerCredentials, persist: Bool) async {
        do {
            let newClient = try HarnessClient(credentials: credentials)
            if persist {
                try KeychainStore.save(credentials)
            }
            self.credentials = credentials
            self.client = newClient
            requestPushPermissions()
            await refreshAll()
            await syncPendingDeviceToken()
        } catch {
            self.errorMessage = error.localizedDescription
        }
    }

    func disconnect() {
        KeychainStore.clear()
        credentials = nil
        client = nil
        sessions = []
        workspaces = []
        providers = []
        models = []
        selectedSessionID = nil
        errorMessage = nil
    }

    func refreshAll() async {
        guard let client else { return }
        isLoading = true
        defer { isLoading = false }
        do {
            if let health = try? await client.health() {
                serverHostname = health.hostname
            }
            sessions = try await client.listSessions()
            errorMessage = nil
            await refreshAuxiliaryData()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func refreshAuxiliaryData() async {
        guard let client else { return }
        if let ws = try? await client.listWorkspaces() {
            workspaces = ws.workspaces
        }
        if let provs = try? await client.listProviders() {
            providers = provs
        }
        if let list = try? await client.listModels() {
            models = list
        }
    }

    func createSession(
        workdir: String?,
        provider: String? = nil,
        model: String?,
        mode: ExecutionMode
    ) async -> SessionDetail? {
        guard let client else { return nil }
        do {
            let detail = try await client.createSession(
                workdir: workdir,
                provider: provider,
                model: model,
                mode: mode
            )
            await refreshAll()
            selectedSessionID = detail.id
            return detail
        } catch {
            errorMessage = error.localizedDescription
            return nil
        }
    }

    func deleteSession(id: String) async {
        guard let client else { return }
        do {
            try await client.deleteSession(id: id)
            sessions.removeAll { $0.id == id }
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func registerAPNsToken(_ hexToken: String) {
        pendingAPNsToken = hexToken
        Task {
            await syncPendingDeviceToken()
        }
    }

    private func syncPendingDeviceToken() async {
        guard let token = pendingAPNsToken, let client else { return }
        #if DEBUG
        let isSandbox = true
        #else
        let isSandbox = false
        #endif
        let name = UIDevice.current.name
        try? await client.registerDevice(token: token, sandbox: isSandbox, deviceName: name)
    }

    private func requestPushPermissions() {
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { granted, _ in
            guard granted else { return }
            DispatchQueue.main.async {
                UIApplication.shared.registerForRemoteNotifications()
            }
        }
    }
}
