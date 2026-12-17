import Foundation
import Testing

/// The app's string catalogs (spec §9.5: the interface is English and Russian, following the
/// system; the CLI's output and the contract stay English). This test keeps the catalog honest:
/// every key the interface can show has a Russian value, the value is not an empty string and
/// not the English text left in by mistake, and every placeholder of the key survives.
///
/// A second test reads the sources: a simple key passed to `String(localized:)` must be in the
/// catalog, and the only `Text(verbatim:)` is the reveal's value, which is never translated.
@Suite struct LocalizationTests {
    static let macos = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent()

    static let resources = macos.appending(path: "Sources/Hostler/Resources")

    static let featureTables = [
        "RecreateController.swift": "Secrets", "ExportController.swift": "Secrets",
        "ImportController.swift": "Secrets", "TouchIDUnlock.swift": "Secrets",
        "MasterPasswordKeychain.swift": "Secrets", "RecreateSheet.swift": "Secrets",
        "ExportSheet.swift": "Secrets", "ImportSheet.swift": "Secrets",
        "AboutView.swift": "About", "UpdateCommandsSheet.swift": "About",
        "AboutPresentation.swift": "About", "ProcessMemory.swift": "About",
    ]

    /// The tokens that stay as they are in Russian: names, protocols, and templates that hold
    /// no words at all.
    static let technical: Set<String> = [
        "Android", "Finder", "OK", "VPN", "Wi-Fi", "agent-device", "hostler", "iOS", "usb", "—",
        "Touch ID", "Keychain", "github.com/tapyard/hostler", "ssh", "zip", "index.crates.io",
        "%@ · pid %lld",
        // Templates whose only words are names and contract-neutral tokens.
        "%lld", "agent-device (%@)", "Doctor — %@", "hostler doctor — %@", "hostler, %@",
        "%@ · pid %@ · %@", "id %@",
    ]

    struct Catalog {
        var keys: [String: (english: String, russian: String?)]
    }

    static func catalogs() throws -> [String: Catalog] {
        let files = try FileManager.default.contentsOfDirectory(at: resources, includingPropertiesForKeys: nil)
        var tables: [String: Catalog] = [:]
        for file in files where file.pathExtension == "xcstrings" {
            tables[file.deletingPathExtension().lastPathComponent] = try catalog(file)
        }
        return tables
    }

    static func catalog(_ catalogURL: URL) throws -> Catalog {
        let data = try Data(contentsOf: catalogURL)
        let root = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        #expect(root["sourceLanguage"] as? String == "en")
        let strings = try #require(root["strings"] as? [String: Any])
        var keys: [String: (english: String, russian: String?)] = [:]
        for (key, value) in strings {
            let entry = try #require(value as? [String: Any], "\(key)")
            let localizations = try #require(entry["localizations"] as? [String: Any], "\(key)")
            func text(_ language: String) -> String? {
                guard let unit = (localizations[language] as? [String: Any])?[
                    "stringUnit"] as? [String: Any] else { return nil }
                return unit["value"] as? String
            }
            if catalogURL.lastPathComponent != "Localizable.xcstrings" {
                #expect(text("en")?.isEmpty == false, "no English for \(key.debugDescription)")
            }
            keys[key] = (text("en") ?? key, text("ru"))
        }
        return Catalog(keys: keys)
    }

    static func placeholders(_ text: String) -> [String] {
        let regex = try! NSRegularExpression(pattern: #"%(?:\d+\$)?(?:ll|l|h)?[@a-zA-Z%]"#)
        let range = NSRange(text.startIndex..., in: text)
        return regex.matches(in: text, range: range).compactMap { match in
            Range(match.range, in: text).map { String(text[$0]) }
        }.sorted()
    }

    static func hasWords(_ text: String) -> Bool {
        var rest = text
        for placeholder in placeholders(text) { rest = rest.replacingOccurrences(
            of: placeholder, with: "") }
        return rest.contains { $0.isLetter || $0.isNumber }
    }

    @Test func theCatalogIsSubstantial() throws {
        let tables = try Self.catalogs()
        let catalog = try #require(tables["Localizable"])
        #expect(tables["Secrets"] != nil)
        #expect(tables["About"] != nil)
        #expect(catalog.keys.count >= 400, "only \(catalog.keys.count) keys")
    }

    @Test func everyCatalogHasRussianTextWithTheSamePlaceholders() throws {
        for (table, catalog) in try Self.catalogs() {
            for (key, entry) in catalog.keys {
                let name = "\(table) / \(key.debugDescription)"
                let russian = entry.russian ?? ""
                #expect(!russian.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                        "no Russian for \(name)")
                if russian == entry.english, !Self.technical.contains(key), Self.hasWords(key) {
                    Issue.record("the Russian text of \(name) is still English")
                }
                #expect(Self.placeholders(key) == Self.placeholders(russian),
                        "the placeholders of \(name) changed in \(russian.debugDescription)")
            }
        }
    }

    /// Check plain keys against the table the call actually uses. Xcode extracts interpolations.
    @Test func everyPlainKeyInTheSourcesIsInTheCatalog() throws {
        let tables = try Self.catalogs()
        let regex = try NSRegularExpression(
            pattern: #"String\(\s*localized:\s*"([^"\\\n]*)"\s*(?:,\s*table:\s*"([^"]+)")?\s*[,)]"#)
        var checked = 0
        for url in try Self.sources() {
            let text = try String(contentsOf: url, encoding: .utf8)
            let range = NSRange(text.startIndex..., in: text)
            for match in regex.matches(in: text, range: range) {
                guard let keyRange = Range(match.range(at: 1), in: text) else { continue }
                let key = String(text[keyRange])
                let table = Range(match.range(at: 2), in: text).map { String(text[$0]) } ?? "Localizable"
                checked += 1
                #expect(tables[table]?.keys[key] != nil,
                        "\(url.lastPathComponent) has \(key.debugDescription) outside \(table)")
                if let expected = Self.featureTables[url.lastPathComponent] {
                    #expect(table == expected, "\(url.lastPathComponent) must use \(expected)")
                }
            }
        }
        #expect(checked >= 200, "only \(checked) plain keys found")
    }

    /// A bare SwiftUI literal silently uses Localizable instead of the feature's table.
    @Test func featureFilesUseExplicitlyLocalizedStrings() throws {
        let bare = try NSRegularExpression(
            pattern: #"\b(?:Text|Button|Label|Toggle|Picker|Menu|GroupBox|Section|TextField|SecureField|Link|LabeledContent|DisclosureGroup|navigationTitle|help|accessibilityLabel|accessibilityHint|alert|confirmationDialog)\s*\(\s*""#)
        for url in try Self.sources() where Self.featureTables[url.lastPathComponent] != nil {
            let text = try String(contentsOf: url, encoding: .utf8)
            let range = NSRange(text.startIndex..., in: text)
            #expect(bare.firstMatch(in: text, range: range) == nil,
                    "\(url.lastPathComponent) contains a bare SwiftUI literal")
            // Every `String(localized:)` of a feature file names its table, interpolated ones too.
            let calls = text.components(separatedBy: "String(localized:").dropFirst()
            for call in calls {
                // The call's own text: it may run over lines (`table:` on the next one).
                let head = call.prefix(400)
                #expect(head.contains("table: \"\(Self.featureTables[url.lastPathComponent]!)\""),
                        "\(url.lastPathComponent): a String(localized:) has no table")
            }
        }
    }

    /// The reveal's value is drawn verbatim on purpose and is the only such text (spec §9.6).
    @Test func onlyTheRevealsValueIsVerbatim() throws {
        var files: [String] = []
        for url in try Self.sources() {
            if try String(contentsOf: url, encoding: .utf8).contains("Text(verbatim:") {
                files.append(url.lastPathComponent)
            }
        }
        #expect(files == ["RevealView.swift"], "\(files)")
    }

    static func sources() throws -> [URL] {
        let root = macos.appending(path: "Sources")
        let enumerator = try #require(FileManager.default.enumerator(
            at: root, includingPropertiesForKeys: nil))
        var urls: [URL] = []
        for case let url as URL in enumerator where url.pathExtension == "swift" {
            urls.append(url)
        }
        return urls.sorted { $0.path < $1.path }
    }
}
