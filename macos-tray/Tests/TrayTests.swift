import Foundation

@main
struct TrayTests {
    static func main() throws {
        let decoder = StudioClient.decoder()
        let status = try decoder.decode(
            StudioStatus.self,
            from: Data(
                """
                {"governor":{"state":"YELLOW","reasons":[]}, "cached":true,
                 "status":{"hosts":[
                    {"id":"local","connection":"local","data":{"metrics":{
                        "ram_used_bytes":3072,"ram_total_bytes":4096,"swap_used_bytes":536870912}}},
                    {"id":"peer","connection":"ssh","error":"unreachable"},
                    {"id":"other","data":{"metrics":{"ram_total_bytes":0}}}
                 ]}}
                """.utf8))
        precondition(status.governor?.state == "YELLOW")
        precondition(status.hostSummary == "2/3 online")
        precondition(status.hosts.first?.line == "Local · Online · RAM 75% · Swap 0.5 GiB")
        precondition(status.hosts[1].line == "peer · Offline")
        precondition(status.hosts[2].line == "other · Online")

        let roster = try decoder.decode(
            Roster.self,
            from: Data(
                """
                {"working":1,"idle":1,"total_workers":2,"workers":[
                    {"host":"local","state":"idle","pid":1},
                    {"host":"peer","state":"working","harness":"future","pid":42,
                     "worktree":"/private","current_action":"omitted","elapsed":"00:07"}
                ]}
                """.utf8))
        precondition(roster.activeCount == 1)
        precondition(roster.topWorkers == ["Future · peer · #42 · 00:07"])
        let pending = try decoder.decode(Roster.self, from: Data(#"{"status":"pending"}"#.utf8))
        precondition(pending.activeCount == nil)
        let empty = try decoder.decode(Roster.self, from: Data(#"{"workers":[]}"#.utf8))
        precondition(empty.activeCount == 0)

        let quota = try decoder.decode(
            Quota.self,
            from: Data(
                """
                {"status":"ok","providers":[
                    {"provider":"future","status":"low","remaining_percent":18,"extra":1},
                    {"provider":"old","status":"stale","remaining_percent":3,"stale":true},
                    {"provider":"other","status":"auth_required","remaining_percent":null},
                    {"provider":"invalid","remaining_percent":101}
                ]}
                """.utf8))
        precondition(quota.lowest == 18)
        precondition(quota.providers?[1].line == "Old · 3% cached")
        precondition(quota.providers?[2].line == "Other · Sign in required")
        let symbols = ["GREEN", "YELLOW", "RED", "Unknown"].map { Snapshot.indicator(for: $0).symbol }
        precondition(Set(symbols).count == symbols.count)
        precondition(Snapshot.indicator(for: "future").symbol == symbols.last)
        let full = Snapshot(studio: status, roster: roster, quota: quota)
        precondition(full.title == "Keel · 1 active · 18%")
        let offline = Snapshot(studio: nil, roster: nil, quota: nil)
        precondition(offline.title == "Keel · Offline")
        let partial = Snapshot(studio: status, roster: pending, quota: nil)
        precondition(partial.online && partial.title == "Keel")
        let healthOnly = Snapshot(
            health: Health(status: "ok", service: "keel-ui"),
            studio: nil, roster: nil, quota: nil)
        precondition(healthOnly.online && healthOnly.title == "Keel")
        let partialRoster = try decoder.decode(
            Roster.self,
            from: Data(
                """
                {"working":0,"hosts_probed":0,"hosts_unavailable":["peer"],
                 "workers":[{"state":"working","glass_url":"http://localhost:9090"}]}
                """.utf8))
        precondition(partialRoster.activeCount == nil)
        precondition(partialRoster.workerSummary == "Unavailable (1 host offline)")
        precondition(partialRoster.workers?.first?.glassUrl == "http://localhost:9090")
        let depleted = try decoder.decode(
            Quota.self,
            from: Data(
                """
                {"providers":[{"provider":"new","remaining_percent":0,"status":"low"}]}
                """.utf8))
        precondition(depleted.lowest == 0)
        let busy = try decoder.decode(
            Roster.self,
            from: Data(
                """
                {"workers":[{"state":"working"},{"state":"working"},{"state":"working"},
                            {"state":"working"},{"state":"working"},{"state":"working"}]}
                """.utf8))
        precondition(busy.activeCount == 6 && busy.topWorkers.count == 5)

        let local = Endpoint.studio("http://localhost:8080/")
        precondition(local.absoluteString == "http://127.0.0.1:8080")
        precondition(Endpoint.workers(local).absoluteString == "http://127.0.0.1:8080/#/workers")
        precondition(Endpoint.bind(Endpoint.studio(nil)) == "127.0.0.1:7420")
        precondition(Endpoint.bind(Endpoint.studio("http://[::1]:8080")) == "[::1]:8080")
        precondition(Endpoint.bind(Endpoint.studio("https://localhost:8080")) == nil)
        for invalid in [
            "file:///tmp/test", "http://127.0.0.1.example.org", "http://localhost@remote",
            "http://remote@127.0.0.1", "http://localhost:65536", "http://localhost:0",
            "http://localhost/#fragment", "http://localhost/?query", "http://localhost/other",
            "https://node.example.ts.net", "http://100.64.0.1", "http://0.0.0.0",
        ] {
            precondition(Endpoint.studio(invalid) == Endpoint.studio(nil))
            precondition(Endpoint.rex(configured: nil, advertised: invalid) == nil)
        }
        for valid in ["https://node.example.ts.net", "http://100.64.0.1:8080"] {
            precondition(Endpoint.rex(configured: valid, advertised: nil) != nil)
        }
        precondition(Endpoint.rex(configured: "http://100.128.0.1", advertised: nil) == nil)
        precondition(Endpoint.rex(configured: nil, advertised: "http://localhost:9090")?.port == 9090)
        print("Tray contracts passed")
    }
}
