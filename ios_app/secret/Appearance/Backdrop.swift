import Combine
import SwiftUI

/// Slowly changing gradient noise in the chosen colours.
struct Backdrop: View {
    @Environment(\.displayScale) private var displayScale
    private var appearance: Appearance { .shared }

    private static var base: Color {
        #if os(macOS)
        Color(nsColor: .windowBackgroundColor)
        #else
        Color(uiColor: .systemBackground)
        #endif
    }

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 30, paused: !appearance.isMoving)) { context in
            Rectangle().fill(.white).colorEffect(shader(at: context.date))
        }
        .ignoresSafeArea()
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    private func shader(at date: Date) -> Shader {
        let look = appearance.look
        let colors = look.colors.map(\.color)
        return ShaderLibrary.backdrop(
            .color(Self.base), .color(colors[0]), .color(colors[1]), .color(colors[2]), .color(colors[3]),
            .float(appearance.time(at: date)), .float(Double(look.seed)),
            .float(120 + look.size * 520), .float(look.warp * 1.6), .float(look.strength * 0.8), .float(look.grain), .float(displayScale))
    }
}

extension View {
    /// Shows the chosen background behind a screen, also when that is a list or a form.
    func backdrop() -> some View {
        // No branch around the content: turning it on or off must not reset the screen.
        let isOn = Appearance.shared.look.hasBackdrop
        return scrollContentBackground(isOn ? .hidden : .automatic)
            .background { if isOn { Backdrop() } }
    }
}

/// Applies the look to the whole app, and stops the motion when nobody should see it.
struct AppearanceRoot: ViewModifier {
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reducesMotion
    @State private var savesPower = ProcessInfo.processInfo.isLowPowerModeEnabled
    private var appearance: Appearance { .shared }

    func body(content: Content) -> some View {
        content
            .tint(.brand)
            .onAppear { appearance.applyTheme() }
            .onChange(of: appearance.look.theme) { appearance.applyTheme() }
            .onChange(of: scenePhase == .active && !reducesMotion && !savesPower, initial: true) { _, runs in
                appearance.isRunning = runs
                appearance.applyTheme()
            }
            .onReceive(NotificationCenter.default.publisher(for: .NSProcessInfoPowerStateDidChange).receive(on: DispatchQueue.main)) { _ in
                savesPower = ProcessInfo.processInfo.isLowPowerModeEnabled
            }
    }
}
