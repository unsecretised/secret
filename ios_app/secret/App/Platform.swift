#if os(iOS)
import Photos
#endif
import SwiftUI
import WidgetKit

#if os(macOS)
typealias PlatformImage = NSImage
#else
typealias PlatformImage = UIImage
#endif

extension Image {
    init(platform image: PlatformImage) {
        #if os(macOS)
        self.init(nsImage: image)
        #else
        self.init(uiImage: image)
        #endif
    }
}

enum Clipboard {
    static func copy(_ text: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #else
        UIPasteboard.general.string = text
        #endif
    }
}

#if os(iOS)
enum Photos {
    private struct NotAllowed: LocalizedError {
        var errorDescription: String? { "Secret may not add to Photos. Allow it in Settings › Apps › Secret › Photos." }
    }

    /// Adds a picture as it is, without converting it. Photos calls back on its own queue, so this must not be on the main actor.
    @concurrent nonisolated static func save(_ picture: Data, name: String?) async throws {
        let status = await PHPhotoLibrary.requestAuthorization(for: .addOnly)
        guard status == .authorized || status == .limited else { throw NotAllowed() }
        try await PHPhotoLibrary.shared().performChanges {
            let options = PHAssetResourceCreationOptions()
            options.originalFilename = name
            PHAssetCreationRequest.forAsset().addResource(with: .photo, data: picture, options: options)
        }
    }
}
#endif

enum Widgets {
    static func reload() { WidgetCenter.shared.reloadAllTimelines() }
}

var deviceName: String {
    #if os(macOS)
    Host.current().localizedName ?? "Mac"
    #else
    UIDevice.current.name
    #endif
}

extension View {
    func inlineTitle() -> some View {
        #if os(iOS)
        navigationBarTitleDisplayMode(.inline)
        #else
        self
        #endif
    }

    /// For names, codes, and addresses: nothing should correct them.
    func verbatimInput() -> some View {
        #if os(iOS)
        autocorrectionDisabled().textInputAutocapitalization(.never)
        #else
        autocorrectionDisabled()
        #endif
    }

    func urlInput() -> some View {
        #if os(iOS)
        verbatimInput().keyboardType(.URL)
        #else
        verbatimInput()
        #endif
    }

    /// Sheets on the Mac are as small as they can be unless told otherwise.
    func sheetSize(width: CGFloat = 540, height: CGFloat = 560) -> some View {
        #if os(macOS)
        frame(minWidth: width, idealWidth: width, minHeight: height, idealHeight: height)
        #else
        self
        #endif
    }
}
