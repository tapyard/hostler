import AppKit
import Foundation
import HostlerKit
import SwiftUI
import Testing
@testable import Hostler

/// Device run step 15 (P7d): with no secrets database, "Import from an archive…" showed a sheet
/// for less than 0.4 s and no open panel. The sheet's `.task` ran the open panel while the
/// sheet was still being presented; `runModal` returned at once, and the sheet closed itself.
/// Here the import sheet is presented for real, from the no-database state, with a panel that
/// answers nothing: it must stay presented on "Choose the Archive…" and ask no panel by itself.
@Suite(.timeLimit(.minutes(1))) @MainActor struct ImportSheetPresentationTests {
    @MainActor final class CountingPanel: OpenPanelPresenting {
        private(set) var archivesAsked = 0
        func chooseFile(message: String) async -> URL? { nil }
        func chooseArchive(message: String) async -> URL? {
            archivesAsked += 1
            return nil
        }
        func chooseSaveLocation(message: String, defaultName: String) async -> URL? { nil }
        func moveToTrash(_ url: URL) async -> Bool { false }
    }

    struct Host: View {
        let model: AppModel
        let dismissed: Box<Bool>
        @State private var sheet: SecretsSheet? = .importing

        var body: some View {
            Color.clear
                .frame(width: 600, height: 400)
                .sheet(item: $sheet, onDismiss: { dismissed.value = true }) { _ in
                    ImportSheet(importer: model.importer, gate: model.gate, projects: [],
                                databaseMissing: true)
                }
        }
    }

    @Test func theNoDatabaseImportSheetStaysAndWaitsForTheClick() async throws {
        let panel = CountingPanel()
        let model = AppModel(env: .fake(openPanel: panel))
        let dismissed = Box(false)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: 400),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: Host(model: model, dismissed: dismissed))
        window.orderFrontRegardless()
        defer { window.close() }

        // The sheet's task ran (it is presented), then nothing closes it.
        let deadline = Date().addingTimeInterval(10)
        while model.importer.step != .choosing, Date() < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        #expect(model.importer.step == .choosing)
        try await Task.sleep(for: .milliseconds(800))
        #expect(!dismissed.value)
        #expect(window.attachedSheet != nil)
        #expect(panel.archivesAsked == 0)

        // The click's path: a cancelled panel keeps the sheet on its step.
        #expect(await model.importer.chooseArchive() == false)
        try await Task.sleep(for: .milliseconds(300))
        #expect(panel.archivesAsked == 1)
        #expect(model.importer.step == .choosing)
        #expect(!dismissed.value)
    }
}
