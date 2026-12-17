import HostlerKit
import Testing
@testable import Hostler

/// The window's routing of a notification's click (plan Task 11; spec §9.4: "a notification
/// opens the popover or the matching window section"). `AppModel.open` sets
/// `requestedSection`; the sidebar follows it.
@Suite struct SectionRoutingTests {
    @Test func aQueueClickSelectsTheQueue() {
        var section: WindowSection? = .allDevices
        var device: String? = "device:android:1"
        var machine: String?
        SectionRouting.apply(.queue, section: &section, device: &device, machine: &machine)
        #expect(section == .queue)
        // The device the person had open is left as it was.
        #expect(device == "device:android:1")
    }

    @Test func aDeviceClickSelectsAllDevicesAndThatDevice() {
        var section: WindowSection? = .queue
        var device: String?
        var machine: String?
        SectionRouting.apply(.device(ResourceId("device:android:1")), section: &section,
                             device: &device, machine: &machine)
        #expect(section == .allDevices)
        #expect(device == "device:android:1")
    }

    @Test func aReplacementOpensSecretsAndAboutLeavesTheSectionAlone() {
        var section: WindowSection? = .queue
        var device: String?
        var machine: String?
        SectionRouting.apply(.secrets, section: &section, device: &device, machine: &machine)
        #expect(section == .secrets)
        SectionRouting.apply(.about, section: &section, device: &device, machine: &machine)
        #expect(section == .secrets)
    }

    @Test func aRequestClickChangesNothingHere() {
        var section: WindowSection? = .projects
        var device: String? = "kept"
        var machine: String? = "kept"
        SectionRouting.apply(.popover, section: &section, device: &device, machine: &machine)
        #expect(section == .projects)
        #expect(device == "kept")
        #expect(machine == "kept")
    }

    @Test func aMachineAlertClickSelectsMachinesAndThatMachine() {
        var section: WindowSection? = .queue
        var device: String? = "kept"
        var machine: String?
        SectionRouting.apply(.machine("desktop"), section: &section, device: &device,
                             machine: &machine)
        #expect(section == .machines)
        #expect(machine == "desktop")
        #expect(device == "kept")
    }

    @Test func machinesIsATopLevelEntryAfterAllDevices() {
        #expect(WindowSection.topLevel.prefix(2) == [.allDevices, .machines])
        #expect(WindowSection.machines.id == "machines")
        #expect(WindowSection.machines.title == "Machines")
    }
}
