import SwiftUI

/// Asked for by Siri, the Action button, or the side button.
struct VoiceRequest: Equatable {
    let id = UUID()
    /// Turns the volume up to at least this.
    var volume: Double?
}

#if os(iOS)
import MediaPlayer

/// Speaks with the assistant without typing: listens, sends what you say to a new chat,
/// reads the answer aloud, and listens again.
struct VoiceModeView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.scenePhase) private var scenePhase
    @State private var store = ChatStore()
    @State private var lock = AppLock.shared
    /// You ended it yourself, so it does not start listening again by itself.
    @State private var isStopped = false

    private var voice: Voice { .shared }
    private var dictation: Dictation { voice.dictation }

    /// Listens as soon as it is on the screen and unlocked, and again when asked again.
    private struct Trigger: Equatable { let request: VoiceRequest?; let isReady: Bool }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let said { Text(said).font(.title3).foregroundStyle(.secondary) }
                    if !answer.isEmpty {
                        MarkdownView(text: answer).equatable()
                    } else if store.isAnswering {
                        Text(store.live?.note ?? "Thinking…").foregroundStyle(.secondary)
                    }
                    ForEach(app.approvals.filter { $0.chatId == store.id }) { ApprovalCard(approval: $0) }
                    ForEach(app.questions.filter { $0.chatId == store.id }) { QuestionCard(question: $0) }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
            }
            .defaultScrollAnchor(.bottom)
            .safeAreaInset(edge: .bottom) { controls }
            .navigationTitle("Voice")
            .inlineTitle()
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Close", systemImage: "xmark") { app.voiceRequest = nil } }
                if let id = store.id {
                    ToolbarItem(placement: .primaryAction) {
                        Button("Open Chat") {
                            app.voiceRequest = nil
                            app.open(.chat(id))
                        }
                    }
                }
            }
        }
        .background(.background)
        .task(id: Trigger(request: app.voiceRequest, isReady: scenePhase == .active && !lock.isLocked)) {
            guard scenePhase == .active, !lock.isLocked, let request = app.voiceRequest else { return }
            if let volume = request.volume { SystemVolume.raise(to: volume) }
            listen()
        }
        .onChange(of: dictation.phase) { old, new in
            // The answer was read out: over to you.
            if old == .replying, new == .idle, !isStopped, !store.isAnswering, dictation.error == nil, scenePhase == .active { listen() }
        }
        .onAppear { store.viewers += 1 }
        .onDisappear {
            store.viewers -= 1
            voice.leave(store)
        }
    }

    private var said: String? {
        if dictation.isActive { return dictation.text.isEmpty ? "Listening…" : dictation.text }
        return store.messages.last(where: \.isUser)?.text
    }

    private var answer: String {
        if dictation.isActive { return "" }
        if let live = store.live { return live.parts.filter { $0.type == "text" }.compactMap(\.text).joined(separator: "\n\n") }
        return store.messages.last { !$0.isUser }?.text ?? ""
    }

    private var controls: some View {
        VStack(spacing: 14) {
            if let error = dictation.error ?? store.error { Text(error).font(.callout).multilineTextAlignment(.center) }
            if dictation.isReplying {
                Button(!dictation.hearsYou ? "Stop Speaking" : dictation.speaking ? "Speaking. Talk to interrupt." : "Stop Listening", systemImage: "speaker.slash") {
                    isStopped = true
                    voice.silence()
                }
                .font(.subheadline)
            }
            Button(dictation.isActive ? "Send" : "Speak", systemImage: dictation.isActive ? "arrow.up" : "mic.fill") {
                if dictation.isActive { dictation.finish() } else { listen() }
            }
            .labelStyle(.iconOnly).font(.title).buttonStyle(.borderedProminent).buttonBorderShape(.circle).controlSize(.extraLarge)
        }
        .padding()
        .frame(maxWidth: .infinity)
    }

    private func listen() {
        isStopped = false
        store.error = nil
        voice.listen(in: store)
    }
}

/// iOS lets apps change the volume only through its own slider.
private enum SystemVolume {
    private static var view: MPVolumeView?

    static func raise(to level: Double) {
        let target = Float(min(max(level, 0), 1))
        guard AVAudioSession.sharedInstance().outputVolume < target,
              let window = UIApplication.shared.connectedScenes.compactMap({ ($0 as? UIWindowScene)?.keyWindow }).first else { return }
        let view = view ?? MPVolumeView(frame: CGRect(x: -200, y: -200, width: 100, height: 40))
        if view.window == nil {
            view.alpha = 0.01
            view.isUserInteractionEnabled = false
            window.addSubview(view)
        }
        self.view = view
        Task {
            // The slider works only once it is laid out.
            try? await Task.sleep(for: .milliseconds(150))
            guard let slider = view.subviews.lazy.compactMap({ $0 as? UISlider }).first else { return }
            slider.setValue(target, animated: false)
            slider.sendActions(for: .valueChanged)
        }
    }
}
#endif
