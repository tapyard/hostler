import Foundation
import Testing
import HostlerKit

/// P8a H1c: the device facts of contract 9 as the app decodes them. A `devices.changed`
/// broadcast never carries a standing (the app's facade sends no workspace); a list or show
/// answer for a validated workspace does; `manufacturer` and the wireless `endpoints` are on
/// every device.
@Suite struct DeviceFactsDecodingTests {
    @Test func theBroadcastCarriesNoStanding() throws {
        let frame = try ContractFixtures.json("event.devices.changed.json")
        let event = try JSONDecoder().decode(Event.self, from: #require(frame["event"]).encoded())
        guard case .devicesChanged(let snapshot) = event else {
            Issue.record("not devices.changed: \(event)")
            return
        }
        let device = try #require(snapshot.devices.first)
        #expect(device.standing == nil)
        #expect(device.manufacturer == "Google")
        #expect(device.endpoints == ["192.0.2.10:5555"])
        // Written back, the key stays absent: the app never invents a standing.
        let written = try jsonOf(device)
        #expect(written["standing"] == nil)
    }

    @Test func aListForAWorkspaceCarriesItsStanding() throws {
        let snapshot = try ContractFixtures.decode(DevicesSnapshot.self, "answer.DevicesSnapshot.json")
        let standing = try #require(snapshot.devices.first?.standing)
        #expect(standing.state == .mine)
        #expect(standing.waiting == 1)
        #expect(standing.reservedBy?.workspaceId == "ws-1")
        let claim = try #require(standing.claims.first)
        #expect(claim.kind == .hold)
        #expect(claim.workspaceId == "ws-1")
        #expect(claim.holderPid == 42)
        let detail = try ContractFixtures.decode(DeviceDetail.self, "answer.DeviceDetail.json")
        #expect(detail.info.standing?.state == .mine)
    }

    @Test func aBareDeviceAnswerHasNoStanding() throws {
        let info = try ContractFixtures.decode(DeviceInfo.self, "answer.DeviceInfo.json")
        #expect(info.standing == nil)
        #expect(info.manufacturer == "Google")
    }

    @Test func everyStandingStateDecodes() throws {
        #expect(StandingState.allCases == [.free, .mine, .foreign, .checking, .unknown, .takingOver])
        let decoded = try JSONDecoder().decode([StandingState].self, from: Data(
            #"["free","mine","foreign","checking","unknown","taking_over"]"#.utf8))
        #expect(decoded == StandingState.allCases)
    }

    @Test func workspaceRowsKeepTheirAllocations() throws {
        let rows = try ContractFixtures.decode([WorkspaceListItem].self, "answer.WorkspaceListItemList.json")
        #expect(rows.count == 2)
        let allocated = try #require(rows.first { !$0.allocations.isEmpty })
        #expect(allocated.allocations.allSatisfy { $0.workspaceId == allocated.id })
        #expect(rows.contains { $0.allocations.isEmpty })
    }
}
