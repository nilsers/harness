import SwiftUI
import UIKit
import UserNotifications

final class AppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate, @unchecked Sendable {
    var onDeviceToken: (@MainActor @Sendable (String) -> Void)?
    var onOpenSession: (@MainActor @Sendable (String) -> Void)?

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        return true
    }

    func application(
        _ application: UIApplication,
        didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
    ) {
        let hex = deviceToken.map { String(format: "%02x", $0) }.joined()
        if let callback = onDeviceToken {
            Task { @MainActor in
                callback(hex)
            }
        }
    }

    func application(
        _ application: UIApplication,
        didFailToRegisterForRemoteNotificationsWithError error: Error
    ) {
        // Simulator or unsigned builds cannot register for APNs; fail silently.
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .sound]
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse
    ) async {
        let sessionID = response.notification.request.content.userInfo["session_id"] as? String
        if let sessionID {
            await MainActor.run {
                self.onOpenSession?(sessionID)
            }
        }
    }
}

@main
struct HarnessApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var coordinator = AppCoordinator()

    var body: some Scene {
        WindowGroup {
            RootView(coordinator: coordinator)
                .task {
                    appDelegate.onDeviceToken = { [coordinator] token in
                        coordinator.registerAPNsToken(token)
                    }
                    appDelegate.onOpenSession = { [coordinator] sessionID in
                        coordinator.selectedSessionID = sessionID
                    }
                    await coordinator.bootstrap()
                }
        }
    }
}

struct RootView: View {
    @Bindable var coordinator: AppCoordinator

    var body: some View {
        Group {
            if coordinator.credentials != nil {
                SessionListView(coordinator: coordinator)
            } else {
                PairingView(coordinator: coordinator)
            }
        }
    }
}
