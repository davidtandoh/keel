import AppKit
import Foundation

// Accept origins only. Rebuild the URL from the checked host and port so that
// the network client, browser and child process all use the same destination.
enum Endpoint {
    static func studio(_ configured: String?) -> URL {
        origin(configured) ?? URL(string: "http://127.0.0.1:7420")!
    }

    static func workers(_ studio: URL) -> URL {
        URL(string: "/#/workers", relativeTo: studio)!.absoluteURL
    }

    static func bind(_ studio: URL) -> String? {
        guard studio.scheme == "http", let host = studio.host else { return nil }
        return "\(host == "::1" ? "[::1]" : host):\(studio.port ?? 80)"
    }

    static func rex(configured: String?, advertised: String?) -> URL? {
        origin(configured, allowTailnet: true) ?? origin(advertised)
    }

    private static func origin(_ value: String?, allowTailnet: Bool = false) -> URL? {
        guard let value, value.utf8.count <= 280,
            let match = value.lowercased().wholeMatch(
                of: #/(https?)://([a-z0-9.-]+|\[::1\])(?::([0-9]{1,5}))?/?/#
            )
        else { return nil }
        let host = match.2 == "localhost" ? "127.0.0.1" : String(match.2)
        guard host == "127.0.0.1" || host == "[::1]" || (allowTailnet && isTailnet(host))
        else { return nil }
        var authority = host
        if let digits = match.3 {
            guard let port = UInt16(digits), port > 0 else { return nil }
            authority += ":\(port)"
        }
        return URL(string: "\(match.1)://\(authority)")
    }

    private static func isTailnet(_ host: String) -> Bool {
        if host.wholeMatch(of: /(?:[a-z0-9][a-z0-9-]*\.)+ts\.net/) != nil { return true }
        let octets = host.split(separator: ".", omittingEmptySubsequences: false)
        return octets.count == 4 && octets[0] == "100"
            && (64...127).contains(Int(octets[1]) ?? -1)
            && octets.allSatisfy { UInt8($0).map(String.init) == String($0) }
    }
}

// Menu rows contain short identifiers only. Never display probe errors,
// command lines, worktree paths or session contents.
private func label(_ value: String?, fallback: String) -> String {
    guard let value, !value.isEmpty else { return fallback }
    let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: " ._:-"))
    let text = String(String.UnicodeScalarView(value.unicodeScalars.prefix(32).filter(allowed.contains)))
    return text.isEmpty ? fallback : text
}

struct StudioStatus: Decodable, Sendable {
    struct Governor: Decodable {
        let state: String?
    }

    struct Fleet: Decodable {
        let hosts: [Host]?
        let rexUrl: String?
    }

    struct Host: Decodable {
        struct System: Decodable {
            let metrics: Metrics?
        }

        struct Metrics: Decodable {
            let ramTotalBytes: Double?
            let ramUsedBytes: Double?
            let swapUsedBytes: Double?
        }

        let id: String?
        let connection: String?
        let data: System?

        var line: String {
            let name = id == "local" ? "Local" : label(id, fallback: connection == "local" ? "Local" : "Host")
            guard let data else { return "\(name) · Offline" }
            var parts = [name, "Online"]
            if let used = data.metrics?.ramUsedBytes, let total = data.metrics?.ramTotalBytes,
                total > 0, used >= 0, used <= total
            {
                parts.append("RAM \(Int((used / total * 100).rounded()))%")
            }
            if let swap = data.metrics?.swapUsedBytes, swap >= 0 {
                parts.append(String(format: "Swap %.1f GiB", swap / 1_073_741_824))
            }
            return parts.joined(separator: " · ")
        }
    }

    let governor: Governor?
    let status: Fleet?
    let rexUrl: String?

    var hosts: [Host] { status?.hosts ?? [] }
    var hostSummary: String {
        guard !hosts.isEmpty else { return "Hosts unknown" }
        return "\(hosts.lazy.filter { $0.data != nil }.count)/\(hosts.count) online"
    }
}

struct Roster: Decodable, Sendable {
    struct Worker: Decodable {
        let state: String?
        let harness: String?
        let host: String?
        let pid: UInt32?
        let elapsed: String?
        let glassUrl: String?

        var line: String {
            var parts = [label(harness, fallback: "Worker").capitalized, label(host, fallback: "Host")]
            if let pid { parts.append("#\(pid)") }
            if let elapsed { parts.append(label(elapsed, fallback: "—")) }
            return parts.joined(separator: " · ")
        }
    }

    let status: String?
    let working: Int?
    let hostsProbed: Int?
    let hostsUnavailable: [String]?
    let workers: [Worker]?

    var unavailableCount: Int { hostsUnavailable?.count ?? 0 }

    var activeCount: Int? {
        if status == "pending" || status == "unavailable" { return nil }
        if hostsProbed == 0 && unavailableCount > 0 { return nil }
        if let working, working >= 0 { return working }
        return workers?.lazy.filter { $0.state == "working" }.count
    }

    var workerSummary: String {
        if status == "pending" { return "Checking…" }
        guard let count = activeCount else {
            return unavailableCount > 0 ? "Unavailable (\(unavailableCount) host offline)" : "Unavailable"
        }
        if unavailableCount > 0 {
            return "\(count) (\(unavailableCount) host unreachable)"
        }
        return "\(count)"
    }

    var topWorkers: [String] {
        guard let activeCount else { return [] }
        return (workers ?? []).lazy.filter { $0.state == "working" }.prefix(min(activeCount, 5)).map(\.line)
    }
}

struct Quota: Decodable, Sendable {
    struct Provider: Decodable {
        let provider: String?
        let status: String?
        let remainingPercent: Int?
        let stale: Bool?

        var cached: Bool { stale == true || status == "stale" }
        var percent: Int? {
            guard let remainingPercent, (0...100).contains(remainingPercent),
                status != "auth_required", status != "unavailable", status != "not_configured"
            else { return nil }
            return remainingPercent
        }

        var line: String {
            let name = label(provider, fallback: "Provider").capitalized
            if let percent { return "\(name) · \(percent)% \(cached ? "cached" : "left")" }
            let reading =
                switch status {
                case "ok": "Available"
                case "low": "Low"
                case "auth_required": "Sign in required"
                case "not_configured": "Not configured"
                case "stale": "Cached"
                default: "Unavailable"
                }
            return "\(name) · \(reading)"
        }
    }

    let status: String?
    let providers: [Provider]?

    var lowest: Int? {
        providers?.lazy.filter { !$0.cached }.compactMap(\.percent).min()
    }
}

struct Health: Decodable, Sendable {
    let status: String?
    let service: String?
}

struct Snapshot: Sendable {
    let health: Health?
    let studio: StudioStatus?
    let roster: Roster?
    let quota: Quota?

    init(health: Health? = nil, studio: StudioStatus?, roster: Roster?, quota: Quota?) {
        self.health = health
        self.studio = studio
        self.roster = roster
        self.quota = quota
    }

    var online: Bool {
        health?.status == "ok" || studio?.status != nil || studio?.governor != nil
            || roster?.workers != nil || quota?.providers != nil
            || roster?.status == "pending" || quota?.status == "pending"
    }

    var governor: String {
        online ? label(studio?.governor?.state, fallback: "Unknown") : "Offline"
    }

    static func indicator(for band: String) -> (symbol: String, color: NSColor) {
        switch band {
        case "GREEN": ("checkmark.circle.fill", .systemGreen)
        case "YELLOW": ("exclamationmark.triangle.fill", .systemYellow)
        case "RED": ("xmark.octagon.fill", .systemRed)
        default: ("questionmark.circle", .secondaryLabelColor)
        }
    }

    var title: String {
        guard online else { return "Keel · Offline" }
        var parts = ["Keel"]
        if let active = roster?.activeCount { parts.append("\(active) active") }
        if let lowest = quota?.lowest { parts.append("\(lowest)%") }
        return parts.joined(separator: " · ")
    }
}

private final class NoRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest
    ) async -> URLRequest? {
        nil
    }
}

struct StudioClient: Sendable {
    let base: URL
    let session: URLSession

    static func decoder() -> JSONDecoder {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return decoder
    }

    init(base: URL) {
        self.base = base
        let config = URLSessionConfiguration.ephemeral
        // Match Studio probe deadlines (diagnostics 5s, workers 4s, quota CLI 7s).
        config.timeoutIntervalForRequest = 8.0
        config.timeoutIntervalForResource = 10.0
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        config.connectionProxyDictionary = [:]
        session = URLSession(configuration: config, delegate: NoRedirects(), delegateQueue: nil)
    }

    func read(forceRefresh: Bool = false) async -> Snapshot {
        async let health: Health? = get("health", forceRefresh: false)
        async let status: StudioStatus? = get("status", forceRefresh: forceRefresh)
        async let roster: Roster? = get("workers", forceRefresh: forceRefresh)
        async let quota: Quota? = get("quota", forceRefresh: forceRefresh)
        return await Snapshot(health: health, studio: status, roster: roster, quota: quota)
    }

    private func get<T: Decodable & Sendable>(_ resource: String, forceRefresh: Bool) async -> T? {
        // Match Studio's response limit even for chunked or compressed bodies.
        let limit = 2 * 1024 * 1024
        guard var components = URLComponents(
            url: base.appendingPathComponent("api/\(resource)"), resolvingAgainstBaseURL: false)
        else { return nil }
        if forceRefresh {
            components.queryItems = [URLQueryItem(name: "refresh", value: "1")]
        }
        guard let url = components.url else { return nil }
        do {
            let (bytes, response) = try await session.bytes(from: url)
            defer { bytes.task.cancel() }
            guard (response as? HTTPURLResponse)?.statusCode == 200, response.expectedContentLength <= limit
            else { return nil }
            var data = Data()
            for try await byte in bytes {
                guard data.count < limit else { return nil }
                data.append(byte)
            }
            return try Self.decoder().decode(T.self, from: data)
        } catch {
            // Each endpoint fails independently. The next poll retries it.
            return nil
        }
    }
}

@MainActor
final class KeelMenuBar: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private let client = StudioClient(
        base: Endpoint.studio(ProcessInfo.processInfo.environment["KEEL_STUDIO_URL"]))
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private var timer: Timer?
    private var poll: Task<Void, Never>?
    private var pendingRefresh = false
    private var pendingForceRefresh = false
    private var snapshot: Snapshot?
    private var child: Process?
    private var stopping = false
    private var launchError: String?

    private var rexURL: URL? {
        Endpoint.rex(
            configured: ProcessInfo.processInfo.environment["KEEL_REX_URL"],
            advertised: snapshot?.studio?.rexUrl
                ?? snapshot?.studio?.status?.rexUrl
                ?? snapshot?.roster?.workers?.compactMap(\.glassUrl).first)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        item.button?.title = "Keel · Checking"
        let menu = NSMenu()
        menu.delegate = self
        menu.autoenablesItems = false
        item.menu = menu
        refresh()
        let cadence = Timer(
            timeInterval: 10, target: self, selector: #selector(timerFired(_:)),
            userInfo: nil, repeats: true)
        RunLoop.main.add(cadence, forMode: .common)
        timer = cadence
    }

    func applicationWillTerminate(_ notification: Notification) {
        timer?.invalidate()
        poll?.cancel()
        client.session.invalidateAndCancel()
    }

    @objc private func timerFired(_ timer: Timer) { pollNow(forceRefresh: false) }

    @objc private func refresh() { pollNow(forceRefresh: true) }

    private func pollNow(forceRefresh: Bool) {
        if poll != nil {
            pendingRefresh = true
            pendingForceRefresh = pendingForceRefresh || forceRefresh
            return
        }
        poll = Task {
            let next = await client.read(forceRefresh: forceRefresh)
            guard !Task.isCancelled else { return }
            snapshot = next
            if next.online { launchError = nil }
            updateButton(next)
            poll = nil
            if pendingRefresh {
                let queuedForce = pendingForceRefresh
                pendingRefresh = false
                pendingForceRefresh = false
                pollNow(forceRefresh: queuedForce)
            }
        }
    }

    private func updateButton(_ state: Snapshot) {
        let indicator = Snapshot.indicator(for: state.governor)
        let symbol = NSImage(systemSymbolName: indicator.symbol, accessibilityDescription: state.governor)
        item.button?.image =
            state.online ? symbol?.withSymbolConfiguration(.init(paletteColors: [indicator.color])) : nil
        item.button?.imagePosition = .imageLeading
        item.button?.title = state.title
        item.button?.toolTip =
            "Keel Studio · \(state.governor) · \(state.studio?.hostSummary ?? "Hosts unknown")"
    }

    // Build a stable menu on open. A poll must not move a row under the pointer.
    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        let online = snapshot?.online == true
        let state = snapshot?.governor ?? "Checking"
        heading("Keel Studio", in: menu)
        row("Governor · \(state)", in: menu)
        if online, let snapshot {
            let hosts = row("Hosts · \(snapshot.studio?.hostSummary ?? "Unknown")", in: menu)
            if let reports = snapshot.studio?.hosts, !reports.isEmpty {
                let sub = NSMenu()
                let visible = reports.prefix(12)
                for host in visible { row(host.line, in: sub) }
                if reports.count > visible.count {
                    row("+\(reports.count - visible.count) more in Studio", in: sub)
                }
                hosts.submenu = sub
                hosts.isEnabled = true
            }
            menu.addItem(.separator())
            heading("Quotas", in: menu)
            if let providers = snapshot.quota?.providers, !providers.isEmpty {
                let visible = providers.prefix(8)
                for provider in visible { row(provider.line, in: menu) }
                if providers.count > visible.count {
                    row("+\(providers.count - visible.count) more in Studio", in: menu)
                }
            } else {
                let pending = snapshot.quota?.status == "pending"
                row(pending ? "Checking quotas…" : "No quota data", in: menu)
            }
            menu.addItem(.separator())
            let workerSummary = snapshot.roster?.workerSummary ?? "Unavailable"
            row("Active Workers · \(workerSummary)", in: menu, action: #selector(openWorkers))
            for worker in snapshot.roster?.topWorkers ?? [] {
                row(worker, in: menu, action: #selector(openWorkers)).indentationLevel = 1
            }
        } else if let launchError {
            row(launchError, in: menu)
        }
        menu.addItem(.separator())
        row("Open Studio", in: menu, action: #selector(openStudio), key: "o")
        row("Open REx", in: menu, action: #selector(openRex)).isEnabled = rexURL != nil
        if isManagedStudioAlive() {
            row(stopping ? "Stopping Studio…" : "Stop Studio", in: menu, action: #selector(stopStudio))
                .isEnabled = !stopping
        } else if online {
            row("Stop Studio…", in: menu, action: #selector(stopStudio))
        } else {
            row("Start Studio", in: menu, action: #selector(startStudio))
                .isEnabled = snapshot != nil && Endpoint.bind(client.base) != nil
        }
        row("Refresh Now", in: menu, action: #selector(refresh), key: "r")
        menu.addItem(.separator())
        row("Quit", in: menu, action: #selector(quit), key: "q")
    }

    @discardableResult
    private func row(_ title: String, in menu: NSMenu, action: Selector? = nil, key: String = "")
        -> NSMenuItem
    {
        let entry = menu.addItem(withTitle: title, action: action, keyEquivalent: key)
        entry.target = self
        entry.isEnabled = action != nil
        return entry
    }

    private func heading(_ title: String, in menu: NSMenu) {
        row(title, in: menu).attributedTitle = NSAttributedString(
            string: title,
            attributes: [
                .font: NSFont.boldSystemFont(ofSize: NSFont.systemFontSize),
                .foregroundColor: NSColor.labelColor,
            ])
    }

    @objc private func openStudio() { NSWorkspace.shared.open(client.base) }
    @objc private func openWorkers() { NSWorkspace.shared.open(Endpoint.workers(client.base)) }
    @objc private func openRex() {
        if let rexURL { NSWorkspace.shared.open(rexURL) }
    }

    @objc private func startStudio() {
        guard child == nil, snapshot?.online == false, let bind = Endpoint.bind(client.base)
        else { return }
        let files = FileManager.default
        let paths = [
            files.homeDirectoryForCurrentUser.appendingPathComponent(".local/bin/keel").path,
            "/opt/homebrew/bin/keel", "/usr/local/bin/keel",
        ]
        let binary = paths.first(where: files.isExecutableFile(atPath:))
        let process = Process()
        process.executableURL = URL(fileURLWithPath: binary ?? "/usr/bin/env")
        process.arguments = (binary == nil ? ["keel"] : []) + ["ui", "--bind", bind]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        process.terminationHandler = { [weak self] finished in
            Task { @MainActor in
                guard let self, self.child === finished else { return }
                if !self.stopping && finished.terminationStatus != 0 {
                    self.launchError =
                        finished.terminationStatus == 127
                        ? "Keel not found · Check installation" : "Studio exited · Check the bind address"
                }
                self.child = nil
                self.stopping = false
                Self.clearManagedPid(matching: finished.processIdentifier)
                self.restartPoll()
            }
        }
        do {
            try process.run()
            child = process
            Self.writeManagedPid(process.processIdentifier)
            launchError = nil
            restartPoll()
        } catch {
            launchError = "Could not launch Keel"
        }
    }

    // Discard any reply from before the child started or exited.
    private func restartPoll() {
        poll?.cancel()
        poll = nil
        pendingRefresh = false
        pendingForceRefresh = false
        pollNow(forceRefresh: true)
    }

    private static var managedPidURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".keel/menubar-studio.pid")
    }

    private static func writeManagedPid(_ pid: pid_t) {
        let dir = managedPidURL.deletingLastPathComponent()
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        guard !isSymlink(managedPidURL.path) else { return }
        try? "\(pid)\n".write(to: managedPidURL, atomically: true, encoding: .utf8)
    }

    private static func isSymlink(_ path: String) -> Bool {
        (try? FileManager.default.attributesOfItem(atPath: path)[.type] as? FileAttributeType)
            == .typeSymbolicLink
    }

    private static func readLiveManagedPid() -> pid_t? {
        guard !isSymlink(managedPidURL.path),
            let raw = try? String(contentsOf: managedPidURL, encoding: .utf8)
                .trimmingCharacters(in: .whitespacesAndNewlines),
            let pid = pid_t(raw), pid > 1, kill(pid, 0) == 0, isKeelProcess(pid)
        else { return nil }
        return pid
    }

    private static func isKeelProcess(_ pid: pid_t) -> Bool {
        let probe = Process()
        let pipe = Pipe()
        probe.executableURL = URL(fileURLWithPath: "/bin/ps")
        probe.arguments = ["-p", "\(pid)", "-o", "comm="]
        probe.standardOutput = pipe
        probe.standardError = FileHandle.nullDevice
        guard (try? probe.run()) != nil else { return false }
        probe.waitUntilExit()
        guard probe.terminationStatus == 0 else { return false }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        let comm = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        return URL(fileURLWithPath: comm).lastPathComponent == "keel"
    }

    private static func clearManagedPid(matching pid: pid_t? = nil) {
        guard !isSymlink(managedPidURL.path) else { return }
        if let pid {
            guard let raw = try? String(contentsOf: managedPidURL, encoding: .utf8)
                .trimmingCharacters(in: .whitespacesAndNewlines),
                pid_t(raw) == pid
            else { return }
        }
        try? FileManager.default.removeItem(at: managedPidURL)
    }

    private func isManagedStudioAlive() -> Bool {
        child != nil || Self.readLiveManagedPid() != nil
    }

    @objc private func stopStudio() {
        if let child {
            if child.isRunning && !stopping {
                stopping = true
                child.terminate()
            }
            return
        }
        if let pid = Self.readLiveManagedPid() {
            stopping = true
            _ = kill(pid, SIGTERM)
            Self.clearManagedPid(matching: pid)
            stopping = false
            restartPoll()
            return
        }
        let alert = NSAlert()
        alert.messageText = "Studio started outside this menu"
        alert.informativeText =
            "Press Control-C in the terminal that started Studio, or stop it in its service manager."
        alert.addButton(withTitle: "OK")
        alert.runModal()
    }

    @objc private func quit() { NSApp.terminate(nil) }
}

#if !TESTING
    @main
    enum App {
        @MainActor static func main() {
            let app = NSApplication.shared
            let delegate = KeelMenuBar()
            app.setActivationPolicy(.accessory)
            app.delegate = delegate
            withExtendedLifetime(delegate) { app.run() }
        }
    }
#endif
