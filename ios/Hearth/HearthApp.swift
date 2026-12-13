import SwiftUI
import UserNotifications

@main
struct HearthApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @Environment(\.scenePhase) private var phase
    @State private var store = Store.shared

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(store)
                .onAppear {
                    store.open()
                    if store.snapshot?.mock == false {
                        Notifications.requestPermission()
                    }
                }
                // irc:// and ircs:// links open here.
                .onOpenURL { url in store.act("open_url", ["url": url.absoluteString]) }
        }
        .onChange(of: phase) { _, p in store.scenePhase(p) }
    }
}

final class AppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        return true
    }

    // The model only asks for a notification when it is worth one, so show it even in the foreground.
    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        [.banner, .sound]
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        guard let tag = (response.notification.request.content.userInfo["tag"] as? String).flatMap(UInt64.init) else { return }
        await MainActor.run { _ = Store.shared.act("notification_tapped", ["tag": tag]) }
    }
}
