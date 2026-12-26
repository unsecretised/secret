import SwiftUI

/// The words that speech gets wrong: how to say them, and what they are misheard as.
struct DictionaryView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false
    @State private var editing: SpeechWord?

    var body: some View {
        ResourceList("/v1/dictionary", empty: Empty(
            "No words", Feature.dictionary.icon, "Add names and terms that are said or written down wrong, or tell the assistant how to say them.")) {
            (word: SpeechWord) in
            Button { editing = word } label: {
                Row(word.word, details(word)) {
                    if word.author == "agent" { Image(systemName: "sparkles").foregroundStyle(.secondary).accessibilityLabel("Saved by the assistant") }
                }
            }
            .buttonStyle(.plain)
            .deletable(app, "Delete “\(word.word)”?", message: "Speech goes back to its own way with it.", path: "/v1/dictionary/\(API.escape(word.word))")
        }
        .toolbar { Button("Add Word", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { WordEditor(word: nil) }
        .sheet(item: $editing) { WordEditor(word: $0) }
    }

    private func details(_ word: SpeechWord) -> String {
        [word.say.map { "Said “\($0)”" }, word.heard.isEmpty ? nil : "Misheard as " + word.heard.map { "“\($0)”" }.joined(separator: ", ")]
            .compactMap(\.self).joined(separator: " · ")
    }
}

private struct WordEditor: View {
    let word: SpeechWord?
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var say: String
    @State private var heard: String

    init(word: SpeechWord?) {
        self.word = word
        _name = State(initialValue: word?.word ?? "")
        _say = State(initialValue: word?.say ?? "")
        _heard = State(initialValue: word?.heard.joined(separator: "\n") ?? "")
    }

    private var trimmed: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        EditorSheet(title: word?.word ?? "New Word", canSave: !trimmed.isEmpty) {
            let wrong = heard.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
            try await app.api.call("PUT", "/v1/dictionary/\(API.escape(trimmed))", ["say": .nonEmpty(say), "heard": .of(wrong)])
            return true
        } fields: {
            if word == nil {
                Section { TextField("Word", text: $name, prompt: Text("Nguyen")).verbatimInput() } footer: {
                    Text("As it is written. A word that is already there is replaced.")
                }
            }
            Section { TextField("Say it as", text: $say, prompt: Text("win")).verbatimInput() } footer: {
                Text("How it sounds, spelled in ordinary words. Leave it empty if it is said as it is written.")
            }
            Section { TextArea(prompt: "One on each line", text: $heard, minHeight: 80) } header: { Text("Misheard as") } footer: {
                Text("Whenever you say something that is written down like this, it is replaced by the word. Leave out anything you could really mean.")
            }
        }
    }
}
