import AppKit
import Foundation
import UniformTypeIdentifiers

/// The file choosers of the values features: the key file (spec §9.6: "optional key file
/// chosen with an open panel"), and P7d's archive to import, the archive to export to, and the
/// imported archive moved to the Trash (R2.3a, R2.5a). OS-facing, so the controllers are tested
/// with a fake.
@MainActor
public protocol OpenPanelPresenting: AnyObject {
    /// One existing file chosen by the person; `nil` when cancelled.
    func chooseFile(message: String) async -> URL?
    /// One existing zip archive; `nil` when cancelled.
    func chooseArchive(message: String) async -> URL?
    /// Where to write a new zip archive, `defaultName` offered; `nil` when cancelled. The panel
    /// itself asks before an existing file is replaced.
    func chooseSaveLocation(message: String, defaultName: String) async -> URL?
    /// Moves `url` to the Trash; `true` when it went.
    func moveToTrash(_ url: URL) async -> Bool
}

/// `NSOpenPanel` / `NSSavePanel`, run modally: one file, no folders. The caller closes the
/// popover first and reveals it again after (the reference app's `transcribeFile`), since a
/// click in the panel would dismiss it anyway.
@MainActor
public final class NSOpenPanelPresenter: OpenPanelPresenting {
    public init() {}

    public func chooseFile(message: String) async -> URL? {
        choose(message: message, types: nil)
    }

    public func chooseArchive(message: String) async -> URL? {
        choose(message: message, types: [.zip])
    }

    public func chooseSaveLocation(message: String, defaultName: String) async -> URL? {
        let panel = NSSavePanel()
        panel.message = message
        panel.nameFieldStringValue = defaultName
        panel.allowedContentTypes = [.zip]
        panel.canCreateDirectories = true
        NSApp.activate(ignoringOtherApps: true)
        guard panel.runModal() == .OK else { return nil }
        return panel.url
    }

    public func moveToTrash(_ url: URL) async -> Bool {
        do {
            try await NSWorkspace.shared.recycle([url])
            return true
        } catch {
            return false
        }
    }

    private func choose(message: String, types: [UTType]?) -> URL? {
        let panel = NSOpenPanel()
        panel.message = message
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.resolvesAliases = true
        if let types { panel.allowedContentTypes = types }
        NSApp.activate(ignoringOtherApps: true)
        guard panel.runModal() == .OK else { return nil }
        return panel.url
    }
}
