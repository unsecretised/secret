import SwiftUI

/// How the app looks. Kept on this device only.
struct Look: Codable, Equatable {
    var theme = Theme.system
    var accent = Accent.blue
    var customAccent = RGB(0.10, 0.40, 0.96)

    var hasBackdrop = true
    var palette = Palette.aurora
    var customColors = Palette.aurora.presetColors
    /// All from 0 to 1.
    var strength = 0.45
    var size = 0.5
    var warp = 0.5
    var grain = 0.25
    var speed = 0.3
    var seed = 1

    var colors: [RGB] { palette == .custom ? customColors : palette.presetColors }
}

struct RGB: Codable, Hashable {
    var red, green, blue: Double

    init(_ red: Double, _ green: Double, _ blue: Double) { (self.red, self.green, self.blue) = (red, green, blue) }

    init(_ color: Color) {
        let color = color.resolve(in: EnvironmentValues())
        self.init(Double(color.red), Double(color.green), Double(color.blue))
    }

    var color: Color { Color(.sRGB, red: red, green: green, blue: blue) }

    /// Whether dark text reads better on it than white.
    var isLight: Bool {
        func linear(_ value: Double) -> Double { value <= 0.04045 ? value / 12.92 : pow((value + 0.055) / 1.055, 2.4) }
        return 0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue) > 0.4
    }
}

enum Theme: String, Codable, CaseIterable, Identifiable {
    case system, light, dark
    var id: Self { self }
    var title: String { self == .system ? "Automatic" : rawValue.capitalized }
}

enum Accent: String, Codable, CaseIterable, Identifiable {
    case blue, purple, pink, red, orange, green, graphite, custom
    var id: Self { self }

    func color(custom: RGB) -> Color {
        switch self {
        case .blue: Color("AccentColor")
        case .purple: RGB(0.56, 0.33, 0.90).color
        case .pink: RGB(0.88, 0.27, 0.56).color
        case .red: RGB(0.86, 0.25, 0.25).color
        case .orange: RGB(0.86, 0.42, 0.10).color
        case .green: RGB(0.13, 0.58, 0.36).color
        case .graphite: RGB(0.45, 0.47, 0.52).color
        case .custom: custom.color
        }
    }

    /// The closest of the Mac's own accent colours, for what does not follow the tint.
    var systemNumber: Int {
        switch self {
        case .graphite, .custom: -1
        case .red: 0
        case .orange: 1
        case .green: 3
        case .blue: 4
        case .purple: 5
        case .pink: 6
        }
    }
}

enum Palette: String, Codable, CaseIterable, Identifiable {
    case aurora, dusk, ocean, ember, moss, mist, custom
    var id: Self { self }

    var presetColors: [RGB] {
        switch self {
        case .aurora, .custom: [RGB(0.16, 0.36, 0.92), RGB(0.10, 0.72, 0.70), RGB(0.50, 0.28, 0.90), RGB(0.36, 0.86, 0.56)]
        case .dusk: [RGB(0.32, 0.22, 0.72), RGB(0.90, 0.36, 0.56), RGB(0.98, 0.60, 0.38), RGB(0.18, 0.24, 0.62)]
        case .ocean: [RGB(0.04, 0.28, 0.62), RGB(0.08, 0.56, 0.82), RGB(0.12, 0.76, 0.78), RGB(0.18, 0.32, 0.86)]
        case .ember: [RGB(0.80, 0.18, 0.20), RGB(0.96, 0.46, 0.16), RGB(0.98, 0.74, 0.30), RGB(0.56, 0.12, 0.34)]
        case .moss: [RGB(0.14, 0.42, 0.28), RGB(0.48, 0.66, 0.28), RGB(0.12, 0.56, 0.50), RGB(0.82, 0.78, 0.42)]
        case .mist: [RGB(0.42, 0.46, 0.54), RGB(0.64, 0.68, 0.74), RGB(0.50, 0.50, 0.60), RGB(0.34, 0.40, 0.48)]
        }
    }
}

@Observable
final class Appearance {
    static let shared = Appearance()
    private static let key = "appearance"

    var look: Look {
        didSet {
            guard look != oldValue else { return }
            if look.speed != oldValue.speed { rebase(speed: oldValue.speed) }
            if let data = try? JSONEncoder().encode(look) { UserDefaults.standard.set(data, forKey: Self.key) }
        }
    }

    /// Whether the background may move now: not while the app is inactive, for example.
    var isRunning = false {
        didSet {
            guard isRunning != oldValue else { return }
            if oldValue { rebase(speed: look.speed) }
            since = .now
        }
    }

    var isMoving: Bool { isRunning && look.speed > 0 }

    // The motion goes on from where it was after a pause or a change of speed. Every screen shows the same moment.
    private var elapsed = 0.0
    private var since = Date.now

    private init() {
        look = UserDefaults.standard.data(forKey: Self.key).flatMap { try? JSONDecoder().decode(Look.self, from: $0) } ?? Look()
    }

    func time(at date: Date) -> Double {
        elapsed + (isRunning ? max(date.timeIntervalSince(since), 0) * look.speed : 0)
    }

    private func rebase(speed: Double) {
        let now = Date.now
        elapsed += max(now.timeIntervalSince(since), 0) * speed
        since = now
    }

    /// Set on the app or its windows, so that sheets and alerts follow too.
    func applyTheme() {
        #if os(macOS)
        NSApp.appearance = switch look.theme {
        case .system: nil
        case .light: NSAppearance(named: .aqua)
        case .dark: NSAppearance(named: .darkAqua)
        }
        #else
        let style: UIUserInterfaceStyle = switch look.theme {
        case .system: .unspecified
        case .light: .light
        case .dark: .dark
        }
        for case let scene as UIWindowScene in UIApplication.shared.connectedScenes {
            for window in scene.windows { window.overrideUserInterfaceStyle = style }
        }
        #endif
    }
}

extension Color {
    /// The accent colour chosen for the app. `accentColor` would be whatever is chosen in the Mac's system settings.
    static var brand: Color {
        let look = Appearance.shared.look
        return look.accent.color(custom: look.customAccent)
    }

    /// Text on top of `brand`.
    static var onBrand: Color {
        let look = Appearance.shared.look
        return look.accent == .custom && look.customAccent.isLight ? .black : .white
    }
}
