// 生成したファイル。直接直さない。
// crates/deck-api の Route から書き出す（crates/deck-api/tests/samples/mod.rs の swift_routes）。`DECK_API_BLESS=1` で生成し直す。

/// API のルート。`tests/fixtures/api/routes.json` と照合する想定。
public enum DeckRoute: CaseIterable, Sendable {
    // MARK: - state
    case getState
    case streamEvents
    case listTimeline
    case refreshSources
    case getWorkDetail

    // MARK: - sessions
    case startSession
    case getSession
    case listAgents
    case listMessages
    case listChat
    case sendMessage
    case uploadAttachment
    case getAttachment
    case getBlock
    case interruptSession
    case forkSession
    case closeSession
    case getSessionDiff
    case listCheckpoints
    case createCheckpoint
    case restoreCheckpoint
    case getCheckpointDiff
    case getSessionSkills
    case addBinding
    case removeBinding

    // MARK: - attention
    case answerAttention
    case listResolvedAttention
    case markAttentionSeen
    case recordAttentionGroup
    case listAttentionGroups

    // MARK: - dot
    case listCoordinators
    case getCoordinator
    case createCoordinator
    case sendCoordinatorMessage
    case setDotApproval
    case getDotReport

    // MARK: - ideas
    case listIdeas
    case createIdea
    case promoteIdea
    case getIdea
    case createIdeaDraft
    case updateIdea
    case deleteIdea
    case setIdeaIssueSetting
    case getIdeaConfidenceSettings
    case setIdeaConfidenceSetting

    // MARK: - settings
    case getAgentDefaults
    case setAgentSettings
    case getHarnesses
    case setProjectHarness
    case getClaudeAccounts
    case setProjectClaudeAccount
    case getNotificationSettings
    case setNotificationSettings
    case testNotification
    case getOvernight
    case setOvernight
    case getOvernightSummary
    case getAttentionLimits
    case setAttentionLimit
    case getAttentionPressure
    case getAttentionPressurePolicy
    case setAttentionPressurePolicy
    case listMcpServers
    case setMcpServer
    case deleteMcpServer
    case testMcpServer
    case previewMcpImport
    case importMcpServers

    // MARK: - reports
    case listProgress
    case getProjectActivity
    case getProjectHistory
    case postReport
    case listMcpCalls
    case getReportMedia
    case getReportThumbnail

    // MARK: - projects
    case setProjectActive
    case setProjectKinds
    case getProjectIcon
    case setProjectIcon
    case removeProjectIcon
    case getBoardDrift

    // MARK: - threads
    case listThreads
    case createThread
    case getThread
    case addThreadPost
    case getThreadPostMedia
    case getThreadPostThumbnail
    case updateThreadPostDraft
    case confirmThreadPostDraft
    case sendThreadMessage

    // MARK: - tracks
    case createTrack
    case updateTrack
    case addTrackLink
    case removeTrackLink
    case setTrackAfter
    case triageTrack
    case getSlowRunSettings
    case setSlowRunSetting
    case listSlowRuns

    // MARK: - ui_pick
    case getPickContext
    case uploadPickImage
    case getPickImage
    case listUiNotes
    case createUiNote
    case resendUiNote
    case createUiNoteIssue
    case listProjectMods
    case setProjectMod

    // MARK: - devices
    case listDevices
    case getHostStatus
    case getHostCapacity
    case getCostLedger
    case setDeviceAvailable
    case setProjectHosts

    // MARK: - merge_queue
    case enqueuePr
    case removeMergeQueueEntry
    case moveMergeQueueEntry

    // MARK: - vault
    case listVault
    case getVaultDoc
    case getVaultFile
    case createVaultDoc
    case saveVaultDoc
    case searchVault
    case getVaultLinks
    case listVaultTags
    case getVaultTag

    // MARK: - bot_control
    case getBotControl
    case postBotControl

    public var name: String {
        switch self {
        // MARK: - state
        case .getState: return "get_state"
        case .streamEvents: return "stream_events"
        case .listTimeline: return "list_timeline"
        case .refreshSources: return "refresh_sources"
        case .getWorkDetail: return "get_work_detail"

        // MARK: - sessions
        case .startSession: return "start_session"
        case .getSession: return "get_session"
        case .listAgents: return "list_agents"
        case .listMessages: return "list_messages"
        case .listChat: return "list_chat"
        case .sendMessage: return "send_message"
        case .uploadAttachment: return "upload_attachment"
        case .getAttachment: return "get_attachment"
        case .getBlock: return "get_block"
        case .interruptSession: return "interrupt_session"
        case .forkSession: return "fork_session"
        case .closeSession: return "close_session"
        case .getSessionDiff: return "get_session_diff"
        case .listCheckpoints: return "list_checkpoints"
        case .createCheckpoint: return "create_checkpoint"
        case .restoreCheckpoint: return "restore_checkpoint"
        case .getCheckpointDiff: return "get_checkpoint_diff"
        case .getSessionSkills: return "get_session_skills"
        case .addBinding: return "add_binding"
        case .removeBinding: return "remove_binding"

        // MARK: - attention
        case .answerAttention: return "answer_attention"
        case .listResolvedAttention: return "list_resolved_attention"
        case .markAttentionSeen: return "mark_attention_seen"
        case .recordAttentionGroup: return "record_attention_group"
        case .listAttentionGroups: return "list_attention_groups"

        // MARK: - dot
        case .listCoordinators: return "list_coordinators"
        case .getCoordinator: return "get_coordinator"
        case .createCoordinator: return "create_coordinator"
        case .sendCoordinatorMessage: return "send_coordinator_message"
        case .setDotApproval: return "set_dot_approval"
        case .getDotReport: return "get_dot_report"

        // MARK: - ideas
        case .listIdeas: return "list_ideas"
        case .createIdea: return "create_idea"
        case .promoteIdea: return "promote_idea"
        case .getIdea: return "get_idea"
        case .createIdeaDraft: return "create_idea_draft"
        case .updateIdea: return "update_idea"
        case .deleteIdea: return "delete_idea"
        case .setIdeaIssueSetting: return "set_idea_issue_setting"
        case .getIdeaConfidenceSettings: return "get_idea_confidence_settings"
        case .setIdeaConfidenceSetting: return "set_idea_confidence_setting"

        // MARK: - settings
        case .getAgentDefaults: return "get_agent_defaults"
        case .setAgentSettings: return "set_agent_settings"
        case .getHarnesses: return "get_harnesses"
        case .setProjectHarness: return "set_project_harness"
        case .getClaudeAccounts: return "get_claude_accounts"
        case .setProjectClaudeAccount: return "set_project_claude_account"
        case .getNotificationSettings: return "get_notification_settings"
        case .setNotificationSettings: return "set_notification_settings"
        case .testNotification: return "test_notification"
        case .getOvernight: return "get_overnight"
        case .setOvernight: return "set_overnight"
        case .getOvernightSummary: return "get_overnight_summary"
        case .getAttentionLimits: return "get_attention_limits"
        case .setAttentionLimit: return "set_attention_limit"
        case .getAttentionPressure: return "get_attention_pressure"
        case .getAttentionPressurePolicy: return "get_attention_pressure_policy"
        case .setAttentionPressurePolicy: return "set_attention_pressure_policy"
        case .listMcpServers: return "list_mcp_servers"
        case .setMcpServer: return "set_mcp_server"
        case .deleteMcpServer: return "delete_mcp_server"
        case .testMcpServer: return "test_mcp_server"
        case .previewMcpImport: return "preview_mcp_import"
        case .importMcpServers: return "import_mcp_servers"

        // MARK: - reports
        case .listProgress: return "list_progress"
        case .getProjectActivity: return "get_project_activity"
        case .getProjectHistory: return "get_project_history"
        case .postReport: return "post_report"
        case .listMcpCalls: return "list_mcp_calls"
        case .getReportMedia: return "get_report_media"
        case .getReportThumbnail: return "get_report_thumbnail"

        // MARK: - projects
        case .setProjectActive: return "set_project_active"
        case .setProjectKinds: return "set_project_kinds"
        case .getProjectIcon: return "get_project_icon"
        case .setProjectIcon: return "set_project_icon"
        case .removeProjectIcon: return "remove_project_icon"
        case .getBoardDrift: return "get_board_drift"

        // MARK: - threads
        case .listThreads: return "list_threads"
        case .createThread: return "create_thread"
        case .getThread: return "get_thread"
        case .addThreadPost: return "add_thread_post"
        case .getThreadPostMedia: return "get_thread_post_media"
        case .getThreadPostThumbnail: return "get_thread_post_thumbnail"
        case .updateThreadPostDraft: return "update_thread_post_draft"
        case .confirmThreadPostDraft: return "confirm_thread_post_draft"
        case .sendThreadMessage: return "send_thread_message"

        // MARK: - tracks
        case .createTrack: return "create_track"
        case .updateTrack: return "update_track"
        case .addTrackLink: return "add_track_link"
        case .removeTrackLink: return "remove_track_link"
        case .setTrackAfter: return "set_track_after"
        case .triageTrack: return "triage_track"
        case .getSlowRunSettings: return "get_slow_run_settings"
        case .setSlowRunSetting: return "set_slow_run_setting"
        case .listSlowRuns: return "list_slow_runs"

        // MARK: - ui_pick
        case .getPickContext: return "get_pick_context"
        case .uploadPickImage: return "upload_pick_image"
        case .getPickImage: return "get_pick_image"
        case .listUiNotes: return "list_ui_notes"
        case .createUiNote: return "create_ui_note"
        case .resendUiNote: return "resend_ui_note"
        case .createUiNoteIssue: return "create_ui_note_issue"
        case .listProjectMods: return "list_project_mods"
        case .setProjectMod: return "set_project_mod"

        // MARK: - devices
        case .listDevices: return "list_devices"
        case .getHostStatus: return "get_host_status"
        case .getHostCapacity: return "get_host_capacity"
        case .getCostLedger: return "get_cost_ledger"
        case .setDeviceAvailable: return "set_device_available"
        case .setProjectHosts: return "set_project_hosts"

        // MARK: - merge_queue
        case .enqueuePr: return "enqueue_pr"
        case .removeMergeQueueEntry: return "remove_merge_queue_entry"
        case .moveMergeQueueEntry: return "move_merge_queue_entry"

        // MARK: - vault
        case .listVault: return "list_vault"
        case .getVaultDoc: return "get_vault_doc"
        case .getVaultFile: return "get_vault_file"
        case .createVaultDoc: return "create_vault_doc"
        case .saveVaultDoc: return "save_vault_doc"
        case .searchVault: return "search_vault"
        case .getVaultLinks: return "get_vault_links"
        case .listVaultTags: return "list_vault_tags"
        case .getVaultTag: return "get_vault_tag"

        // MARK: - bot_control
        case .getBotControl: return "get_bot_control"
        case .postBotControl: return "post_bot_control"
        }
    }

    public var method: String {
        switch self {
        // MARK: - state
        case .getState: return "GET"
        case .streamEvents: return "GET"
        case .listTimeline: return "GET"
        case .refreshSources: return "POST"
        case .getWorkDetail: return "GET"

        // MARK: - sessions
        case .startSession: return "POST"
        case .getSession: return "GET"
        case .listAgents: return "GET"
        case .listMessages: return "GET"
        case .listChat: return "GET"
        case .sendMessage: return "POST"
        case .uploadAttachment: return "POST"
        case .getAttachment: return "GET"
        case .getBlock: return "GET"
        case .interruptSession: return "POST"
        case .forkSession: return "POST"
        case .closeSession: return "POST"
        case .getSessionDiff: return "GET"
        case .listCheckpoints: return "GET"
        case .createCheckpoint: return "POST"
        case .restoreCheckpoint: return "POST"
        case .getCheckpointDiff: return "GET"
        case .getSessionSkills: return "GET"
        case .addBinding: return "POST"
        case .removeBinding: return "POST"

        // MARK: - attention
        case .answerAttention: return "POST"
        case .listResolvedAttention: return "GET"
        case .markAttentionSeen: return "POST"
        case .recordAttentionGroup: return "POST"
        case .listAttentionGroups: return "GET"

        // MARK: - dot
        case .listCoordinators: return "GET"
        case .getCoordinator: return "GET"
        case .createCoordinator: return "POST"
        case .sendCoordinatorMessage: return "POST"
        case .setDotApproval: return "POST"
        case .getDotReport: return "GET"

        // MARK: - ideas
        case .listIdeas: return "GET"
        case .createIdea: return "POST"
        case .promoteIdea: return "POST"
        case .getIdea: return "GET"
        case .createIdeaDraft: return "POST"
        case .updateIdea: return "PUT"
        case .deleteIdea: return "POST"
        case .setIdeaIssueSetting: return "POST"
        case .getIdeaConfidenceSettings: return "GET"
        case .setIdeaConfidenceSetting: return "POST"

        // MARK: - settings
        case .getAgentDefaults: return "GET"
        case .setAgentSettings: return "POST"
        case .getHarnesses: return "GET"
        case .setProjectHarness: return "POST"
        case .getClaudeAccounts: return "GET"
        case .setProjectClaudeAccount: return "POST"
        case .getNotificationSettings: return "GET"
        case .setNotificationSettings: return "POST"
        case .testNotification: return "POST"
        case .getOvernight: return "GET"
        case .setOvernight: return "POST"
        case .getOvernightSummary: return "GET"
        case .getAttentionLimits: return "GET"
        case .setAttentionLimit: return "POST"
        case .getAttentionPressure: return "GET"
        case .getAttentionPressurePolicy: return "GET"
        case .setAttentionPressurePolicy: return "PUT"
        case .listMcpServers: return "GET"
        case .setMcpServer: return "POST"
        case .deleteMcpServer: return "POST"
        case .testMcpServer: return "POST"
        case .previewMcpImport: return "POST"
        case .importMcpServers: return "POST"

        // MARK: - reports
        case .listProgress: return "GET"
        case .getProjectActivity: return "GET"
        case .getProjectHistory: return "GET"
        case .postReport: return "POST"
        case .listMcpCalls: return "GET"
        case .getReportMedia: return "GET"
        case .getReportThumbnail: return "GET"

        // MARK: - projects
        case .setProjectActive: return "POST"
        case .setProjectKinds: return "POST"
        case .getProjectIcon: return "GET"
        case .setProjectIcon: return "POST"
        case .removeProjectIcon: return "POST"
        case .getBoardDrift: return "GET"

        // MARK: - threads
        case .listThreads: return "GET"
        case .createThread: return "POST"
        case .getThread: return "GET"
        case .addThreadPost: return "POST"
        case .getThreadPostMedia: return "GET"
        case .getThreadPostThumbnail: return "GET"
        case .updateThreadPostDraft: return "PUT"
        case .confirmThreadPostDraft: return "POST"
        case .sendThreadMessage: return "POST"

        // MARK: - tracks
        case .createTrack: return "POST"
        case .updateTrack: return "POST"
        case .addTrackLink: return "POST"
        case .removeTrackLink: return "POST"
        case .setTrackAfter: return "POST"
        case .triageTrack: return "POST"
        case .getSlowRunSettings: return "GET"
        case .setSlowRunSetting: return "POST"
        case .listSlowRuns: return "GET"

        // MARK: - ui_pick
        case .getPickContext: return "GET"
        case .uploadPickImage: return "POST"
        case .getPickImage: return "GET"
        case .listUiNotes: return "GET"
        case .createUiNote: return "POST"
        case .resendUiNote: return "POST"
        case .createUiNoteIssue: return "POST"
        case .listProjectMods: return "GET"
        case .setProjectMod: return "POST"

        // MARK: - devices
        case .listDevices: return "GET"
        case .getHostStatus: return "GET"
        case .getHostCapacity: return "GET"
        case .getCostLedger: return "GET"
        case .setDeviceAvailable: return "POST"
        case .setProjectHosts: return "POST"

        // MARK: - merge_queue
        case .enqueuePr: return "POST"
        case .removeMergeQueueEntry: return "POST"
        case .moveMergeQueueEntry: return "POST"

        // MARK: - vault
        case .listVault: return "GET"
        case .getVaultDoc: return "GET"
        case .getVaultFile: return "GET"
        case .createVaultDoc: return "POST"
        case .saveVaultDoc: return "POST"
        case .searchVault: return "GET"
        case .getVaultLinks: return "GET"
        case .listVaultTags: return "GET"
        case .getVaultTag: return "GET"

        // MARK: - bot_control
        case .getBotControl: return "GET"
        case .postBotControl: return "POST"
        }
    }

    /// パスのひな形。`{…}` は ID で置き換える。
    public var template: String {
        switch self {
        // MARK: - state
        case .getState: return "/v2/state"
        case .streamEvents: return "/v2/events"
        case .listTimeline: return "/v2/timeline"
        case .refreshSources: return "/v2/sources/refresh"
        case .getWorkDetail: return "/v2/projects/{project}/works/{owner}/{repo}/{issue}"

        // MARK: - sessions
        case .startSession: return "/v2/sessions"
        case .getSession: return "/v2/sessions/{session}"
        case .listAgents: return "/v2/agents"
        case .listMessages: return "/v2/sessions/{session}/messages"
        case .listChat: return "/v2/sessions/{session}/chat"
        case .sendMessage: return "/v2/sessions/{session}/messages"
        case .uploadAttachment: return "/v2/attachments"
        case .getAttachment: return "/v2/attachments/{attachment}"
        case .getBlock: return "/v2/sessions/{session}/blocks/{block}"
        case .interruptSession: return "/v2/sessions/{session}/interrupt"
        case .forkSession: return "/v2/sessions/{session}/fork"
        case .closeSession: return "/v2/sessions/{session}/close"
        case .getSessionDiff: return "/v2/sessions/{session}/diff"
        case .listCheckpoints: return "/v2/sessions/{session}/checkpoints"
        case .createCheckpoint: return "/v2/sessions/{session}/checkpoints"
        case .restoreCheckpoint: return "/v2/sessions/{session}/checkpoints/{checkpoint}/restore"
        case .getCheckpointDiff: return "/v2/sessions/{session}/checkpoints/{checkpoint}/diff"
        case .getSessionSkills: return "/v2/sessions/{session}/skills"
        case .addBinding: return "/v2/bindings"
        case .removeBinding: return "/v2/bindings/remove"

        // MARK: - attention
        case .answerAttention: return "/v2/attention/{attention}/answer"
        case .listResolvedAttention: return "/v2/attention/resolved"
        case .markAttentionSeen: return "/v2/attention/{attention}/seen"
        case .recordAttentionGroup: return "/v2/attention/groups"
        case .listAttentionGroups: return "/v2/attention/groups"

        // MARK: - dot
        case .listCoordinators: return "/v2/coordinators"
        case .getCoordinator: return "/v2/coordinators/{coordinator}"
        case .createCoordinator: return "/v2/coordinators"
        case .sendCoordinatorMessage: return "/v2/coordinators/{coordinator}/messages"
        case .setDotApproval: return "/v2/dot-approvals"
        case .getDotReport: return "/v2/projects/{project}/dot-report"

        // MARK: - ideas
        case .listIdeas: return "/v2/ideas"
        case .createIdea: return "/v2/ideas"
        case .promoteIdea: return "/v2/ideas/{idea}/issue"
        case .getIdea: return "/v2/ideas/{idea}"
        case .createIdeaDraft: return "/v2/ideas/{idea}/draft"
        case .updateIdea: return "/v2/ideas/{idea}/text"
        case .deleteIdea: return "/v2/ideas/{idea}/delete"
        case .setIdeaIssueSetting: return "/v2/idea-issue-settings"
        case .getIdeaConfidenceSettings: return "/v2/idea-confidence-settings"
        case .setIdeaConfidenceSetting: return "/v2/idea-confidence-settings"

        // MARK: - settings
        case .getAgentDefaults: return "/v2/agent-defaults"
        case .setAgentSettings: return "/v2/agent-settings"
        case .getHarnesses: return "/v2/harnesses"
        case .setProjectHarness: return "/v2/project-harness"
        case .getClaudeAccounts: return "/v2/claude-accounts"
        case .setProjectClaudeAccount: return "/v2/project-claude-account"
        case .getNotificationSettings: return "/v2/notification-settings"
        case .setNotificationSettings: return "/v2/notification-settings"
        case .testNotification: return "/v2/notification-settings/test"
        case .getOvernight: return "/v2/overnight"
        case .setOvernight: return "/v2/overnight"
        case .getOvernightSummary: return "/v2/overnight/summary"
        case .getAttentionLimits: return "/v2/attention-limits"
        case .setAttentionLimit: return "/v2/attention-limits"
        case .getAttentionPressure: return "/v2/attention-pressure"
        case .getAttentionPressurePolicy: return "/v2/attention-pressure/{project}/policy"
        case .setAttentionPressurePolicy: return "/v2/attention-pressure/{project}/policy"
        case .listMcpServers: return "/v2/mcp-servers"
        case .setMcpServer: return "/v2/mcp-servers"
        case .deleteMcpServer: return "/v2/mcp-servers/delete"
        case .testMcpServer: return "/v2/mcp-servers/test"
        case .previewMcpImport: return "/v2/mcp-servers/import/preview"
        case .importMcpServers: return "/v2/mcp-servers/import"

        // MARK: - reports
        case .listProgress: return "/v2/projects/{project}/progress"
        case .getProjectActivity: return "/v2/projects/{project}/activity"
        case .getProjectHistory: return "/v2/projects/{project}/history"
        case .postReport: return "/v2/projects/{project}/reports"
        case .listMcpCalls: return "/v2/mcp-calls"
        case .getReportMedia: return "/v2/reports/{report}/media"
        case .getReportThumbnail: return "/v2/reports/{report}/thumbnail"

        // MARK: - projects
        case .setProjectActive: return "/v2/projects/{project}/active"
        case .setProjectKinds: return "/v2/projects/{project}/kinds"
        case .getProjectIcon: return "/v2/projects/{project}/icon"
        case .setProjectIcon: return "/v2/projects/{project}/icon"
        case .removeProjectIcon: return "/v2/projects/{project}/icon/remove"
        case .getBoardDrift: return "/v2/board/drift"

        // MARK: - threads
        case .listThreads: return "/v2/projects/{project}/threads"
        case .createThread: return "/v2/projects/{project}/threads"
        case .getThread: return "/v2/threads/{thread}"
        case .addThreadPost: return "/v2/threads/{thread}/posts"
        case .getThreadPostMedia: return "/v2/thread-posts/{post}/media"
        case .getThreadPostThumbnail: return "/v2/thread-posts/{post}/thumbnail"
        case .updateThreadPostDraft: return "/v2/thread-posts/{post}/draft"
        case .confirmThreadPostDraft: return "/v2/thread-posts/{post}/draft/confirm"
        case .sendThreadMessage: return "/v2/threads/{thread}/messages"

        // MARK: - tracks
        case .createTrack: return "/v2/tracks"
        case .updateTrack: return "/v2/tracks/{track}"
        case .addTrackLink: return "/v2/tracks/{track}/links"
        case .removeTrackLink: return "/v2/tracks/{track}/links/remove"
        case .setTrackAfter: return "/v2/tracks/{track}/after"
        case .triageTrack: return "/v2/tracks/{track}/triage"
        case .getSlowRunSettings: return "/v2/slow-run-settings"
        case .setSlowRunSetting: return "/v2/slow-run-settings"
        case .listSlowRuns: return "/v2/slow-runs"

        // MARK: - ui_pick
        case .getPickContext: return "/v2/ui-pick/context"
        case .uploadPickImage: return "/v2/projects/{project}/ui-pick-images"
        case .getPickImage: return "/v2/ui-pick-images/{image}"
        case .listUiNotes: return "/v2/projects/{project}/ui-notes"
        case .createUiNote: return "/v2/projects/{project}/ui-notes"
        case .resendUiNote: return "/v2/ui-notes/{note}/resend"
        case .createUiNoteIssue: return "/v2/ui-notes/{note}/issue"
        case .listProjectMods: return "/v2/projects/{project}/mods"
        case .setProjectMod: return "/v2/projects/{project}/mods"

        // MARK: - devices
        case .listDevices: return "/v2/devices"
        case .getHostStatus: return "/v2/host-status"
        case .getHostCapacity: return "/v2/host-capacity"
        case .getCostLedger: return "/v2/cost-ledger"
        case .setDeviceAvailable: return "/v2/devices/{device}/available"
        case .setProjectHosts: return "/v2/projects/{project}/hosts"

        // MARK: - merge_queue
        case .enqueuePr: return "/v2/merge-queue"
        case .removeMergeQueueEntry: return "/v2/merge-queue/{entry}/remove"
        case .moveMergeQueueEntry: return "/v2/merge-queue/{entry}/move"

        // MARK: - vault
        case .listVault: return "/v2/projects/{project}/vault"
        case .getVaultDoc: return "/v2/projects/{project}/vault/doc"
        case .getVaultFile: return "/v2/projects/{project}/vault/file"
        case .createVaultDoc: return "/v2/projects/{project}/vault/docs"
        case .saveVaultDoc: return "/v2/projects/{project}/vault/doc"
        case .searchVault: return "/v2/projects/{project}/vault/search"
        case .getVaultLinks: return "/v2/projects/{project}/vault/links"
        case .listVaultTags: return "/v2/projects/{project}/vault/tags"
        case .getVaultTag: return "/v2/projects/{project}/vault/tag"

        // MARK: - bot_control
        case .getBotControl: return "/v2/bot-control"
        case .postBotControl: return "/v2/bot-control"
        }
    }
}
