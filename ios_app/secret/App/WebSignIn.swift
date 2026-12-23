import SwiftUI
import WebKit

/// A web page that is watched until it reaches the address where signing in ends.
/// That address may not load at all, such as one on 127.0.0.1.
struct WebSignIn: Identifiable {
    let id = UUID()
    let title: String
    let url: URL
    let isFinished: (URL) -> Bool
    let finish: (URL) async throws -> Void
}

struct WebSignInView: View {
    let request: WebSignIn
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var isFinishing = false
    @State private var error: String?

    var body: some View {
        NavigationStack {
            WebPage(request: request) { url in
                isFinishing = true
                Task {
                    do {
                        try await request.finish(url)
                        app.changed()
                        dismiss()
                    } catch {
                        self.error = error.localizedDescription
                        isFinishing = false
                    }
                }
            }
            .overlay { if isFinishing { ProgressView().controlSize(.large) } }
            .navigationTitle(request.title)
            .inlineTitle()
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } } }
            .errorAlert($error)
        }
        .sheetSize(width: 560, height: 680)
    }

    final class Coordinator: NSObject, WKNavigationDelegate {
        let request: WebSignIn
        let onFinish: (URL) -> Void
        private var isDone = false

        init(_ request: WebSignIn, onFinish: @escaping (URL) -> Void) {
            self.request = request
            self.onFinish = onFinish
        }

        func makeView() -> WKWebView {
            let configuration = WKWebViewConfiguration()
            configuration.websiteDataStore = .nonPersistent()
            let view = WKWebView(frame: .zero, configuration: configuration)
            view.navigationDelegate = self
            view.load(URLRequest(url: request.url))
            return view
        }

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
            guard let url = action.request.url, request.isFinished(url) else { return .allow }
            if !isDone {
                isDone = true
                onFinish(url)
            }
            return .cancel
        }
    }

    #if os(macOS)
    private struct WebPage: NSViewRepresentable {
        let request: WebSignIn
        let onFinish: (URL) -> Void
        func makeCoordinator() -> Coordinator { Coordinator(request, onFinish: onFinish) }
        func makeNSView(context: Context) -> WKWebView { context.coordinator.makeView() }
        func updateNSView(_ view: WKWebView, context: Context) {}
    }
    #else
    private struct WebPage: UIViewRepresentable {
        let request: WebSignIn
        let onFinish: (URL) -> Void
        func makeCoordinator() -> Coordinator { Coordinator(request, onFinish: onFinish) }
        func makeUIView(context: Context) -> WKWebView { context.coordinator.makeView() }
        func updateUIView(_ view: WKWebView, context: Context) {}
    }
    #endif
}
