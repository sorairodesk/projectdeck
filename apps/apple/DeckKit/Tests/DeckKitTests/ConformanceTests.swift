import Foundation
import XCTest

@testable import DeckKit

/// deck-api の見本（`tests/fixtures/api/`）との準拠テスト。
final class ConformanceTests: XCTestCase {
    /// 見本を型に読み、書き直したものが同じ JSON かを確かめる。
    private func roundTrip<T: Codable>(_ type: T.Type, _ name: String) throws {
        let data = try fixture(name)
        let value = try DeckJSON.decoder().decode(T.self, from: data)
        let written = try DeckJSON.encoder().encode(value)
        XCTAssertEqual(try JSONValue.parse(written), try JSONValue.parse(data), name)
    }

    /// `paused_hold` はアプリの型に出していない（#2176）。知らないわけが来ても、応答を読める。
    private func checkPausedHoldIsLeftOut(_ name: String) throws {
        var object = try XCTUnwrap(JSONSerialization.jsonObject(with: fixture(name)) as? [String: Any])
        var session = try XCTUnwrap(object["session"] as? [String: Any])
        XCTAssertNotNil(session["paused_hold"])
        session["paused_hold"] = "a_new_reason"
        object["session"] = session
        let data = try JSONSerialization.data(withJSONObject: object)
        let written = try DeckJSON.encoder().encode(try DeckJSON.decoder().decode(SessionResponse.self, from: data))
        session["paused_hold"] = nil
        object["session"] = session
        XCTAssertEqual(
            try JSONValue.parse(written), try JSONValue.parse(JSONSerialization.data(withJSONObject: object)), name)
    }

    /// 見本のファイル名から、読む型を決める。新しい見本が増えたら、ここに足すまでテストが落ちる。
    private func check(_ name: String) throws {
        switch name {
        case "state_snapshot": try roundTrip(StateSnapshot.self, name)
        case "agent_list": try roundTrip(AgentList.self, name)
        case "timeline_page": try roundTrip(TimelinePage.self, name)
        case "work_detail": try roundTrip(WorkDetail.self, name)
        case "message_page": try roundTrip(MessagePage.self, name)
        case "block_body": try roundTrip(BlockBody.self, name)
        case "send_request": try roundTrip(SendRequest.self, name)
        case "send_outcome": try roundTrip(SendOutcome.self, name)
        case "start_session_request", "start_session_request_codex": try roundTrip(StartSessionRequest.self, name)
        case "set_agent_settings_request": try roundTrip(SetAgentSettingsRequest.self, name)
        case "agent_settings": try roundTrip(AgentSettings.self, name)
        case "agent_defaults": try roundTrip(AgentDefaults.self, name)
        case "harnesses_response": try roundTrip(HarnessesResponse.self, name)
        case "set_project_harness_request": try roundTrip(SetProjectHarnessRequest.self, name)
        case "claude_accounts_response": try roundTrip(ClaudeAccountsResponse.self, name)
        case "set_project_claude_account_request": try roundTrip(SetProjectClaudeAccountRequest.self, name)
        case "attention_limits": try roundTrip(AttentionLimits.self, name)
        case "attention_seen", "attention_seen_closed": try roundTrip(AttentionSeen.self, name)
        case "seen_request": try roundTrip(SeenRequest.self, name)
        case "set_attention_limit_request": try roundTrip(SetAttentionLimitRequest.self, name)
        case "notification_settings": try roundTrip(NotificationSettings.self, name)
        case "notification_attempt": try roundTrip(NotificationAttempt.self, name)
        case "set_notification_settings_request": try roundTrip(SetNotificationSettingsRequest.self, name)
        case "overnight_mode": try roundTrip(OvernightMode.self, name)
        case "overnight_summary": try roundTrip(OvernightSummary.self, name)
        case "set_overnight_request": try roundTrip(SetOvernightRequest.self, name)
        case "set_dot_approval_request": try roundTrip(SetDotApprovalRequest.self, name)
        case "dot_approval": try roundTrip(DotApproval.self, name)
        case "fork_session_request": try roundTrip(ForkSessionRequest.self, name)
        case "binding_request": try roundTrip(BindingRequest.self, name)
        case "set_project_active_request": try roundTrip(SetProjectActiveRequest.self, name)
        case "set_project_kinds_request": try roundTrip(SetProjectKindsRequest.self, name)
        case "device": try roundTrip(Device.self, name)
        case "device_list": try roundTrip(DeviceList.self, name)
        case "host_status": try roundTrip(HostStatus.self, name)
        case "cost_ledger": try roundTrip(CostLedger.self, name)
        case "cost_ledger_query": try roundTrip(CostLedgerQuery.self, name)
        case "run_tally_table": try roundTrip(RunTallyTable.self, name)
        case "run_tally_query": try roundTrip(RunTallyQuery.self, name)
        case "model_suggestion": try roundTrip(ModelSuggestion.self, name)
        case "model_suggestion_query": try roundTrip(ModelSuggestionQuery.self, name)
        case "calibration_stats": try roundTrip(CalibrationStats.self, name)
        case "calibration_stats_query": try roundTrip(CalibrationStatsQuery.self, name)
        case "set_device_available_request": try roundTrip(SetDeviceAvailableRequest.self, name)
        case "project_hosts": try roundTrip(ProjectHosts.self, name)
        case "set_project_hosts_request": try roundTrip(SetProjectHostsRequest.self, name)
        case "work_binding": try roundTrip(WorkBinding.self, name)
        case "progress_report": try roundTrip(ProgressReport.self, name)
        case "report_upload_query": try roundTrip(ReportUploadQuery.self, name)
        case "progress_page": try roundTrip(ProgressPage.self, name)
        case "project_activity_query": try roundTrip(ProjectActivityQuery.self, name)
        case "project_activity": try roundTrip(ProjectActivity.self, name)
        case "dot_report": try roundTrip(DotReport.self, name)
        case "dot_report_empty": try roundTrip(DotReport.self, name)
        case "coordinator_list": try roundTrip(CoordinatorList.self, name)
        case "coordinator_detail": try roundTrip(CoordinatorDetail.self, name)
        case "coordinator": try roundTrip(Coordinator.self, name)
        case "create_coordinator_request": try roundTrip(CreateCoordinatorRequest.self, name)
        case "coordinator_send_outcome": try roundTrip(CoordinatorSendOutcome.self, name)
        case "idea": try roundTrip(Idea.self, name)
        case "idea_list": try roundTrip(IdeaList.self, name)
        case "create_idea_request": try roundTrip(CreateIdeaRequest.self, name)
        case "promote_idea_request": try roundTrip(PromoteIdeaRequest.self, name)
        case "update_idea_request": try roundTrip(UpdateIdeaRequest.self, name)
        case "idea_issue_setting": try roundTrip(IdeaIssueSetting.self, name)
        case "set_idea_issue_setting_request": try roundTrip(SetIdeaIssueSettingRequest.self, name)
        case "idea_confidence_setting": try roundTrip(IdeaConfidenceSetting.self, name)
        case "idea_confidence_setting_list": try roundTrip(IdeaConfidenceSettingList.self, name)
        case "set_idea_confidence_setting_request":
            try roundTrip(SetIdeaConfidenceSettingRequest.self, name)
        case "add_text_post_request": try roundTrip(AddTextPostRequest.self, name)
        case "create_text_thread_request": try roundTrip(CreateTextThreadRequest.self, name)
        case "new_thread": try roundTrip(NewThread.self, name)
        case "thread_list_item": try roundTrip(ThreadListItem.self, name)
        case "thread_list_page": try roundTrip(ThreadListPage.self, name)
        case "record_group_answer_request": try roundTrip(RecordGroupAnswerRequest.self, name)
        case "resolved_attention_list": try roundTrip(ResolvedAttentionList.self, name)
        case "thread_page": try roundTrip(ThreadPage.self, name)
        case "thread_send_outcome": try roundTrip(ThreadSendOutcome.self, name)
        case "thread_post": try roundTrip(ThreadPost.self, name)
        case "chat_page": try roundTrip(ChatPage.self, name)
        case "track": try roundTrip(Track.self, name)
        case "create_track_request": try roundTrip(CreateTrackRequest.self, name)
        case "update_track_request": try roundTrip(UpdateTrackRequest.self, name)
        case "track_link_request": try roundTrip(TrackLinkRequest.self, name)
        case "set_track_after_request": try roundTrip(SetTrackAfterRequest.self, name)
        case "ui_note_page": try roundTrip(UiNotePage.self, name)
        case "create_ui_note_request": try roundTrip(CreateUiNoteRequest.self, name)
        case "resend_ui_note_request": try roundTrip(ResendUiNoteRequest.self, name)
        case "pick_image_ref": try roundTrip(PickImageRef.self, name)
        case "pick_image_upload_query": try roundTrip(PickImageUploadQuery.self, name)
        case "pick_context_query": try roundTrip(PickContextQuery.self, name)
        case "project_mod": try roundTrip(ProjectMod.self, name)
        case "project_mod_list": try roundTrip(ProjectModList.self, name)
        case "set_project_mod_request": try roundTrip(SetProjectModRequest.self, name)
        case "ui_note_sent": try roundTrip(UiNote.self, name)
        case "ui_note_failed": try roundTrip(UiNote.self, name)
        case "pick_context": try roundTrip(PickContext.self, name)
        case "pick_context_without_owner": try roundTrip(PickContext.self, name)
        case "enqueue_pr_request": try roundTrip(EnqueuePrRequest.self, name)
        case "merge_queue_entry_request": try roundTrip(MergeQueueEntryRequest.self, name)
        case "move_merge_queue_entry_request": try roundTrip(MoveMergeQueueEntryRequest.self, name)
        case "attachment_ref": try roundTrip(AttachmentRef.self, name)
        case "attachment_upload_query": try roundTrip(AttachmentUploadQuery.self, name)
        case "attention_stats": try roundTrip(AttentionStats.self, name)
        case "reversal_plan_windowed": try roundTrip(ReversalPlan.self, name)
        case "measurement_contract": try roundTrip(MeasurementContract.self, name)
        case "create_ui_note_issue_request": try roundTrip(CreateUiNoteIssueRequest.self, name)
        case "ui_note_with_issue": try roundTrip(UiNote.self, name)
        case "host_capacity_list": try roundTrip(HostCapacityList.self, name)
        case "project_history": try roundTrip(ProjectHistory.self, name)
        case "project_history_query": try roundTrip(ProjectHistoryQuery.self, name)
        case "mcp_call_page": try roundTrip(McpCallPage.self, name)
        case "mcp_call_query": try roundTrip(McpCallQuery.self, name)
        case "mcp_server_list": try roundTrip(McpServerList.self, name)
        case "mcp_server_name_request": try roundTrip(McpServerNameRequest.self, name)
        case "mcp_server_test": try roundTrip(McpServerTest.self, name)
        case "mcp_import_request": try roundTrip(McpImportRequest.self, name)
        case "mcp_import_preview": try roundTrip(McpImportPreview.self, name)
        case "set_mcp_server_request": try roundTrip(SetMcpServerRequest.self, name)
        case "send_request_with_attachments": try roundTrip(SendRequest.self, name)
        case "send_request_interrupting": try roundTrip(SendRequest.self, name)
        case "session_diff": try roundTrip(SessionDiff.self, name)
        case "checkpoint": try roundTrip(Checkpoint.self, name)
        case "checkpoint_list": try roundTrip(CheckpointList.self, name)
        case "create_checkpoint_request": try roundTrip(CreateCheckpointRequest.self, name)
        case "restore_checkpoint_request": try roundTrip(RestoreCheckpointRequest.self, name)
        case "restore_checkpoint_outcome": try roundTrip(RestoreCheckpointOutcome.self, name)
        case "checkpoint_diff_query": try roundTrip(CheckpointDiffQuery.self, name)
        case "checkpoint_diff", "checkpoint_diff_worktree": try roundTrip(CheckpointDiff.self, name)
        case "session_skill_list", "session_skill_list_empty", "session_skill_list_not_yet",
             "session_skill_list_not_offered":
            try roundTrip(SessionSkillList.self, name)
        case "create_vault_doc_request": try roundTrip(CreateVaultDocRequest.self, name)
        case "save_vault_doc_request": try roundTrip(SaveVaultDocRequest.self, name)
        case "vault_doc", "vault_doc_image": try roundTrip(VaultDoc.self, name)
        case "vault_doc_links": try roundTrip(VaultDocLinks.self, name)
        case "vault_list": try roundTrip(VaultList.self, name)
        case "vault_path_query": try roundTrip(VaultPathQuery.self, name)
        case "vault_search_query": try roundTrip(VaultSearchQuery.self, name)
        case "vault_search_result": try roundTrip(VaultSearchResult.self, name)
        case "vault_tag_docs": try roundTrip(VaultTagDocs.self, name)
        case "vault_tag_query": try roundTrip(VaultTagQuery.self, name)
        case "vault_tags": try roundTrip(VaultTags.self, name)
        case "work_summary_idea_triage": try roundTrip(WorkSummary.self, name)
        case "card_idea": try roundTrip(CardIdea.self, name)
        case "slow_run_setting": try roundTrip(SlowRunSetting.self, name)
        case "slow_run_setting_list": try roundTrip(SlowRunSettingList.self, name)
        case "set_slow_run_setting_request": try roundTrip(SetSlowRunSettingRequest.self, name)
        case "slow_run_query": try roundTrip(SlowRunQuery.self, name)
        case "slow_run_list": try roundTrip(SlowRunList.self, name)
        case "bot_control_status": try roundTrip(BotControlStatus.self, name)
        case "bot_control_command_pause": try roundTrip(BotControlCommand.self, name)
        case "bot_control_response": try roundTrip(BotControlResponse.self, name)
        case _ where name.hasPrefix("merge_queue_entry"): try roundTrip(MergeQueueEntry.self, name)
        case _ where name.hasPrefix("pr_review_"): try roundTrip(PrReview.self, name)
        case _ where name.hasPrefix("answer_request_"): try roundTrip(AnswerRequest.self, name)
        case _ where name.hasPrefix("api_error_"): try roundTrip(ApiError.self, name)
        case _ where name.hasPrefix("triage_track_request_"): try roundTrip(TriageTrackRequest.self, name)
        case _ where name.hasPrefix("track_provenance_"): try roundTrip(TrackProvenance.self, name)
        case _ where name.hasPrefix("attention_item_"): try roundTrip(AttentionItem.self, name)
        case "session_response_paused_for_update": try checkPausedHoldIsLeftOut(name)
        case _ where name.hasPrefix("session_response_"): try roundTrip(SessionResponse.self, name)
        case _ where name.hasPrefix("event_"):
            try roundTrip(EventEnvelope.self, name)
            // 知らない kind を受ける包みでも、同じ値として読める。
            let incoming = try DeckJSON.decoder().decode(IncomingEnvelope.self, from: fixture(name))
            let generated = try DeckJSON.decoder().decode(EventEnvelope.self, from: fixture(name))
            XCTAssertEqual(incoming.event, .known(generated.event), name)
            XCTAssertEqual(incoming.rev, generated.rev, name)
        default: XCTFail("\(name).json を読む型が決まっていない")
        }
    }

    func testEveryFixtureRoundTrips() throws {
        let files = try FileManager.default.contentsOfDirectory(atPath: fixtureDirectory.path)
        // 一つの式にまとめると、macOS の型の確かめが時間切れになる。型を書いて分ける。
        // 注意予算の5件と、似た判断待ちの組の記録の2件（#270）は、deck-api の型に `#[typeshare]` を付けておらず、Swift の型がないので外す。
        // Swift で使うときは、型を生成して `check` に case を足し、ここから外す。
        let skipped: Set<String> = [
            "routes", "constants",
            "attention_pressure_policy_snapshot",
            "attention_pressure_query",
            "attention_pressure_response",
            "pressure_error_body",
            "set_pressure_policy_request",
            "attention_group_log",
            "group_answer",
        ]
        var names: [String] = []
        for file in files where file.hasSuffix(".json") {
            let name = String(file.dropLast(5))
            if !skipped.contains(name) {
                names.append(name)
            }
        }
        XCTAssertFalse(names.isEmpty)
        for name in names.sorted() {
            do {
                try check(name)
            } catch {
                XCTFail("\(name).json: \(error)")
            }
        }
    }

    func testRoutesMatch() throws {
        struct Entry: Decodable, Equatable {
            let name: String
            let method: String
            let path: String
        }
        let expected = try JSONDecoder().decode([Entry].self, from: fixture("routes"))
        let actual = DeckRoute.allCases.map { Entry(name: $0.name, method: $0.method, path: $0.template) }
        XCTAssertEqual(actual, expected)
    }

    func testConstantsMatch() throws {
        let expected = try JSONValue.parse(fixture("constants"))
        XCTAssertEqual(
            expected,
            .object([
                "stale_after_secs": .number(Double(DeckConstants.staleAfterSecs)),
                "rev_header": .string(DeckConstants.revHeader),
                "api_prefix": .string(DeckConstants.apiPrefix),
            ]))
    }

    func testUnknownEventKindIsKeptAsUnknown() throws {
        let json = #"{"rev":7,"at":"2026-12-01T09:30:00Z","event":{"kind":"something_new","data":{"x":1}}}"#
        let envelope = try DeckJSON.decoder().decode(IncomingEnvelope.self, from: Data(json.utf8))
        XCTAssertEqual(envelope.event, .unknown(kind: "something_new"))
        XCTAssertEqual(envelope.rev, 7)
    }

    /// deck-api が足す予定の `source_updated` は、生成した型にまだなくても、足されたあとでも読める。
    func testSourceUpdatedDoesNotBreakDecoding() throws {
        let json = #"""
            {"rev":8,"at":"2026-12-01T09:30:00Z",
             "event":{"kind":"source_updated","data":{"source":"github","state":"failed","message":"x"}}}
            """#
        let envelope = try DeckJSON.decoder().decode(IncomingEnvelope.self, from: Data(json.utf8))
        XCTAssertEqual(envelope.rev, 8)
    }

    func testBrokenKnownEventFails() {
        let json = #"{"rev":7,"at":"2026-12-01T09:30:00Z","event":{"kind":"gap","data":{"since":"x"}}}"#
        XCTAssertThrowsError(
            try DeckJSON.decoder().decode(IncomingEnvelope.self, from: Data(json.utf8)))
    }
}
