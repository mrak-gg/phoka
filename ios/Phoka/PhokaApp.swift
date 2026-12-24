import AVFoundation
import Combine
import SwiftUI

@main struct PhokaApp: App {
    var body: some Scene {
        WindowGroup { MainView().preferredColorScheme(.dark) }
    }
}

/// Only status, pairing and start/stop: everything else is controlled from the PC.
struct MainView: View {
    @StateObject private var server = CameraServer()
    @Environment(\.scenePhase) private var phase
    @State private var allowed = AVCaptureDevice.authorizationStatus(for: .video) == .authorized
    @State private var address = wifiAddress()
    @State private var normalBrightness: CGFloat?
    private let tick = Timer.publish(every: 5, on: .main, in: .common).autoconnect()

    var body: some View {
        ZStack {
            Color(red: 22 / 255, green: 24 / 255, blue: 29 / 255).ignoresSafeArea()
            VStack(alignment: .leading, spacing: 16) {
                Text(server.status ?? (allowed ? "Stopped" : "Camera permission is needed")).font(.title)
                if server.status != nil {
                    Text(address.map { "Wi-Fi address: \($0)" } ?? "Not on Wi-Fi").foregroundStyle(.secondary)
                    Text("Keep Phoka open. iOS turns the camera off when the phone locks or you switch apps.").foregroundStyle(.secondary)
                }
                Text("To pair, type this code in Phoka on your PC. Only needed once, on the same Wi-Fi.").foregroundStyle(.secondary)
                // Not in the app switcher's picture.
                Text(phase == .active ? grouped(pairingCode) : " ").font(.title.monospaced()).textSelection(.enabled)
                Button(server.status != nil ? "Stop" : allowed ? "Start" : "Open settings", action: toggle)
                    .buttonStyle(.borderedProminent).tint(Color(red: 242 / 255, green: 184 / 255, blue: 75 / 255)).foregroundStyle(.black)
            }
            .padding(24)
            .frame(maxWidth: 560, alignment: .leading)
        }
        .task { await begin() }
        .onReceive(tick) { _ in address = wifiAddress() }
        .onChange(of: server.streaming) { _ in updateScreen() }
        .onChange(of: server.status == nil) { _ in updateScreen() }
        .onChange(of: phase) { [old = phase] new in
            // iOS takes the camera and the sockets away in the background.
            if new == .background { server.stop() } else if old == .background { Task { await begin() } }
            updateScreen()
        }
    }

    private func grouped(_ code: String) -> String {
        stride(from: 0, to: code.count, by: 4).map { String(code.dropFirst($0).prefix(4)) }.joined(separator: "-")
    }

    private func begin() async {
        allowed = await AVCaptureDevice.requestAccess(for: .video)
        address = wifiAddress()
        if allowed && UIApplication.shared.applicationState != .background { server.start() }
    }

    private func toggle() {
        if server.status != nil {
            server.stop()
        } else if allowed {
            server.start()
        } else if let url = URL(string: UIApplication.openSettingsURLString) {
            UIApplication.shared.open(url)
        }
    }

    /// The PC can only reach the phone while the screen is on, so it stays on, and dark while streaming.
    /// iOS has one brightness for the whole phone, so it goes back whenever Phoka is not in front.
    private func updateScreen() {
        UIApplication.shared.isIdleTimerDisabled = server.status != nil
        let dark = server.streaming && phase == .active
        if dark && normalBrightness == nil {
            normalBrightness = UIScreen.main.brightness
            UIScreen.main.brightness = 0.01
        } else if !dark, let normal = normalBrightness {
            UIScreen.main.brightness = normal
            normalBrightness = nil
        }
    }
}
