// Every generated type is Sendable (R2-8): this file does not compile otherwise.
//
// Generated from the Rust contract by crates/hostler/src/contract/swift (plan P5 Task 3).
// Never edit by hand: run scripts/macos.sh contract --write.

import AppKit
import Foundation
import HostlerKit
import OSLog
import SwiftUI
import Testing

private func assertSendable<T: Sendable>(_: T.Type) {}

@Test func everyGeneratedTypeIsSendable() {
    assertSendable(AccountAnswer.self)
    assertSendable(AccountAnswerOutcome.self)
    assertSendable(AccountFieldSet.self)
    assertSendable(AccountInfo.self)
    assertSendable(AccountMaterialize.self)
    assertSendable(AccountRemove.self)
    assertSendable(AccountRequestInfo.self)
    assertSendable(AccountRequestNew.self)
    assertSendable(AccountSet.self)
    assertSendable(AcquireOutcome.self)
    assertSendable(AdbState.self)
    assertSendable(AgentDeviceSession.self)
    assertSendable(AlertKind.self)
    assertSendable(AlertLimit.self)
    assertSendable(AppState.self)
    assertSendable(ArchiveAccount.self)
    assertSendable(ArchiveKeyFile.self)
    assertSendable(ArchiveProject.self)
    assertSendable(Blocker.self)
    assertSendable(Check.self)
    assertSendable(CheckStatus.self)
    assertSendable(Claim.self)
    assertSendable(ClaimHistoryItem.self)
    assertSendable(ClaimKind.self)
    assertSendable(ClaimOutcome.self)
    assertSendable(ClaimRelease.self)
    assertSendable(ClaimRequest.self)
    assertSendable(ClaimSelector.self)
    assertSendable(ClaimStarted.self)
    assertSendable(ClaimSummary.self)
    assertSendable(ClaimsSnapshot.self)
    assertSendable(DeclaredAccount.self)
    assertSendable(DeclaredApps.self)
    assertSendable(DeclaredSecret.self)
    assertSendable(Decline.self)
    assertSendable(DeviceDetail.self)
    assertSendable(DeviceInfo.self)
    assertSendable(DeviceKind.self)
    assertSendable(DeviceRemoved.self)
    assertSendable(DevicesSnapshot.self)
    assertSendable(DiskAlert.self)
    assertSendable(DiskThresholds.self)
    assertSendable(DiskUsage.self)
    assertSendable(DoctorReport.self)
    assertSendable(EndReason.self)
    assertSendable(EntrySource.self)
    assertSendable(Envelope<JSONValue>.self)
    assertSendable(ErrorCode.self)
    assertSendable(Event.self)
    assertSendable(ExportKeyFile.self)
    assertSendable(ExportOutcome.self)
    assertSendable(ExportProject.self)
    assertSendable(ExportRequest.self)
    assertSendable(Fix.self)
    assertSendable(FixOutcome.self)
    assertSendable(FixResult.self)
    assertSendable(ForeignClaim.self)
    assertSendable(ForgetRecord.self)
    assertSendable(HeavyAcquire.self)
    assertSendable(HeavyEntry.self)
    assertSendable(HeavyHistoryItem.self)
    assertSendable(HeavyOutcome.self)
    assertSendable(HeavyRelease.self)
    assertSendable(HeavyStarted.self)
    assertSendable(HeavyState.self)
    assertSendable(HelloReply.self)
    assertSendable(HistoryQuery.self)
    assertSendable(HoldBinding.self)
    assertSendable(HostlerCallError.self)
    assertSendable(HostlerClient.self)
    assertSendable(HostlerError.self)
    assertSendable(HostlerMethod.self)
    assertSendable(ImportArchiveOutcome.self)
    assertSendable(ImportArchiveRequest.self)
    assertSendable(ImportEntry.self)
    assertSendable(ImportItem.self)
    assertSendable(ImportKind.self)
    assertSendable(ImportOutcome.self)
    assertSendable(ImportPreview.self)
    assertSendable(ImportPreviewRequest.self)
    assertSendable(ImportProject.self)
    assertSendable(ImportedItem.self)
    assertSendable(InstallChange.self)
    assertSendable(InstallEvent.self)
    assertSendable(InstallSource.self)
    assertSendable(InstallTime.self)
    assertSendable(JSONValue.self)
    assertSendable(LockState.self)
    assertSendable(MachineAlert.self)
    assertSendable(MachineMetrics.self)
    assertSendable(MachineOs.self)
    assertSendable(MachineSample.self)
    assertSendable(MachineState.self)
    assertSendable(MachineThresholds.self)
    assertSendable(MachineView.self)
    assertSendable(MachinesSnapshot.self)
    assertSendable(MainDiskRequest.self)
    assertSendable(Materialize.self)
    assertSendable(MaterializedAccount.self)
    assertSendable(MaterializedSecret.self)
    assertSendable(MethodSpec.self)
    assertSendable(NewVault.self)
    assertSendable(Overview.self)
    assertSendable(PendingPower.self)
    assertSendable(Platform.self)
    assertSendable(PowerAction.self)
    assertSendable(PowerOutcome.self)
    assertSendable(PowerRecord.self)
    assertSendable(PowerRequest.self)
    assertSendable(PowerResult.self)
    assertSendable(ProcessIdentity.self)
    assertSendable(ProjectDecl.self)
    assertSendable(ProjectInfo.self)
    assertSendable(ProjectRef.self)
    assertSendable(ProjectView.self)
    assertSendable(ProjectsSnapshot.self)
    assertSendable(ProofGrant.self)
    assertSendable(Prove.self)
    assertSendable(Purpose.self)
    assertSendable(QueueSnapshot.self)
    assertSendable(QueueStopOutcome.self)
    assertSendable(RangeAllocation.self)
    assertSendable(RangeBurnRun.self)
    assertSendable(RangeDecl.self)
    assertSendable(RangeDefinedBy.self)
    assertSendable(RangeImportBinding.self)
    assertSendable(RangeImportManifest.self)
    assertSendable(RangeImportRecord.self)
    assertSendable(RangeImportValues.self)
    assertSendable(RangePool.self)
    assertSendable(RangePoolDefine.self)
    assertSendable(RangePoolDefinition.self)
    assertSendable(RangePoolKind.self)
    assertSendable(RangePoolOutcome.self)
    assertSendable(RangePoolSet.self)
    assertSendable(RangeReassignOutcome.self)
    assertSendable(RangeRun.self)
    assertSendable(RangeSlotValue.self)
    assertSendable(RangesEnsure.self)
    assertSendable(RangesImport.self)
    assertSendable(RangesImportUndo.self)
    assertSendable(RangesReassign.self)
    assertSendable(RangesShow.self)
    assertSendable(RangesView.self)
    assertSendable(ReadingBool.self)
    assertSendable(ReadingUInt8.self)
    assertSendable(RecreateRequest.self)
    assertSendable(ReleaseOutcome.self)
    assertSendable(Removed.self)
    assertSendable(Request.self)
    assertSendable(RequestState.self)
    assertSendable(RequestsSnapshot.self)
    assertSendable(ResourceId.self)
    assertSendable(ResourceInfo.self)
    assertSendable(ResourceKind.self)
    assertSendable(ResourceState.self)
    assertSendable(ResyncReason.self)
    assertSendable(RunGroup.self)
    assertSendable(SecretImport.self)
    assertSendable(SecretInfo.self)
    assertSendable(SecretList.self)
    assertSendable(SecretRequest.self)
    assertSendable(SecretRequestInfo.self)
    assertSendable(SecretSet.self)
    assertSendable(SecretSource.self)
    assertSendable(SecretState.self)
    assertSendable(SecretText.self)
    assertSendable(SecretsStatus.self)
    assertSendable(SeizeBegin.self)
    assertSendable(SeizeCommit.self)
    assertSendable(SeizeOutcome.self)
    assertSendable(SeizePlan.self)
    assertSendable(SeizeProgress.self)
    assertSendable(SeizeProgressReply.self)
    assertSendable(SeizedFrom.self)
    assertSendable(SeizureRecord.self)
    assertSendable(SensitiveData.self)
    assertSendable(ServiceStatus.self)
    assertSendable(SetOutcome.self)
    assertSendable(Share.self)
    assertSendable(ShareOutcome.self)
    assertSendable(ShutdownAccepted.self)
    assertSendable(SkipReason.self)
    assertSendable(SkippedItem.self)
    assertSendable(StandingClaim.self)
    assertSendable(StandingState.self)
    assertSendable(StandingWorkspace.self)
    assertSendable(StopEvidence.self)
    assertSendable(StopTarget.self)
    assertSendable(Telemetry.self)
    assertSendable(ThresholdsRequest.self)
    assertSendable(ToolPathsSet.self)
    assertSendable(ToolStatus.self)
    assertSendable(Transport.self)
    assertSendable(TransportKind.self)
    assertSendable(UnidentifiedTransport.self)
    assertSendable(Unlock.self)
    assertSendable(UnlockOutcome.self)
    assertSendable(Unshared.self)
    assertSendable(UpdateCheckRequest.self)
    assertSendable(UpdateStatus.self)
    assertSendable(WaitingRequest.self)
    assertSendable(Who.self)
    assertSendable(WorkspaceForget.self)
    assertSendable(WorkspaceForgotten.self)
    assertSendable(WorkspaceInfo.self)
    assertSendable(WorkspaceListItem.self)
    assertSendable(WorkspaceLookup.self)
    assertSendable(WorkspaceLookupQuery.self)
    assertSendable(WorkspaceOutcome.self)
    assertSendable(WorkspacePrune.self)
    assertSendable(WorkspacePruneOutcome.self)
    assertSendable(WorkspacePruneRefusal.self)
    assertSendable(WorkspaceRef.self)
    assertSendable(WorkspaceResolve.self)
    assertSendable(WorkspaceStanding.self)
}

// Each type that can hold a SecretText crosses into a detached task.

private func cross(_ value: AccountAnswer) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: AccountMaterialize) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: AccountSet) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: ExportRequest) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: ImportArchiveRequest) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: ImportEntry) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: ImportPreviewRequest) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: Materialize) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: MaterializedAccount) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: MaterializedSecret) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: NewVault) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: Prove) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: RecreateRequest) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: Request) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: SecretImport) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: SecretSet) async {
    await Task.detached { _ = value }.value
}

private func cross(_ value: Unlock) async {
    await Task.detached { _ = value }.value
}
