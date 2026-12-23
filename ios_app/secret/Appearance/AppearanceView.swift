import SwiftUI

struct AppearanceView: View {
    @Bindable private var appearance = Appearance.shared
    @Environment(\.accessibilityReduceMotion) private var reducesMotion

    var body: some View {
        let look = appearance.look
        Form {
            Section {
                Picker("Theme", selection: $appearance.look.theme) { ForEach(Theme.allCases) { Text($0.title).tag($0) } }
                    .pickerStyle(.segmented)
                Swatches(title: "Accent colour", options: Accent.allCases, selection: $appearance.look.accent) { accent in
                    Circle().fill(accent == .custom ? AnyShapeStyle(Self.rainbow) : AnyShapeStyle(accent.color(custom: look.customAccent)))
                }
                if look.accent == .custom { ColorPicker("Custom accent", selection: color($appearance.look.customAccent), supportsOpacity: false) }
            }
            Section {
                Toggle("Gradient background", isOn: $appearance.look.hasBackdrop)
                if look.hasBackdrop {
                    Swatches(title: "Colours", options: Palette.allCases, selection: $appearance.look.palette) { palette in
                        let colors = (palette == .custom ? look.customColors : palette.presetColors).map(\.color)
                        Circle().fill(LinearGradient(colors: colors, startPoint: .topLeading, endPoint: .bottomTrailing))
                            .overlay { if palette == .custom { Image(systemName: "pencil").font(.caption.bold()).foregroundStyle(.white) } }
                    }
                    if look.palette == .custom {
                        ForEach(look.customColors.indices, id: \.self) { index in
                            ColorPicker("Colour \(index + 1)", selection: color($appearance.look.customColors[index]), supportsOpacity: false)
                        }
                    }
                }
            } header: { Text("Background") }
            if look.hasBackdrop {
                Section {
                    slider("Strength", $appearance.look.strength)
                    slider("Size", $appearance.look.size)
                    slider("Distortion", $appearance.look.warp)
                    slider("Grain", $appearance.look.grain)
                    slider("Motion", $appearance.look.speed)
                    Button("Shuffle Pattern", systemImage: "shuffle") { appearance.look.seed = .random(in: 1...9999) }
                } footer: {
                    Text(reducesMotion ? "The background stands still because Reduce Motion is on." : "The background stands still in Low Power Mode and while the app is not in use.")
                }
            }
            Section {
                Button("Reset Appearance") { appearance.look = Look() }.disabled(look == Look())
            } footer: { Text("Kept on this device only.") }
        }
        .formStyle(.grouped)
    }

    private static let rainbow = AngularGradient(colors: [.red, .yellow, .green, .cyan, .blue, .purple, .red], center: .center)

    private func slider(_ title: String, _ value: Binding<Double>) -> some View {
        LabeledContent(title) { Slider(value: value, in: 0...1) { Text(title) }.labelsHidden().frame(maxWidth: 220) }
    }

    private func color(_ value: Binding<RGB>) -> Binding<Color> {
        Binding(get: { value.wrappedValue.color }, set: { value.wrappedValue = RGB($0) })
    }
}

/// A row of round choices.
private struct Swatches<Option: Identifiable & Hashable & RawRepresentable, Mark: View>: View where Option.RawValue == String {
    let title: String
    let options: [Option]
    @Binding var selection: Option
    @ViewBuilder let mark: (Option) -> Mark

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title)
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 32), spacing: 8)], alignment: .leading, spacing: 8) {
                ForEach(options) { option in
                    Button { selection = option } label: {
                        mark(option)
                            .frame(width: 26, height: 26)
                            .padding(3)
                            .overlay { if option == selection { Circle().strokeBorder(.primary, lineWidth: 2) } }
                            .contentShape(.circle)
                    }
                    .buttonStyle(.plain)
                    .help(option.rawValue.capitalized)
                    .accessibilityLabel(option.rawValue.capitalized)
                    .accessibilityAddTraits(option == selection ? .isSelected : [])
                }
            }
        }
        .padding(.vertical, 4)
    }
}
