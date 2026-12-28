#pragma once

#include <QHash>
#include <QJsonObject>
#include <QJsonValue>
#include <QList>
#include <QMap>
#include <QPair>
#include <QString>
#include <QStringList>

#include <optional>
#include <variant>

// The ref wire protocol (crates/proto/src/lib.rs) as plain data. Timestamps are unix
// epoch milliseconds. Field names follow the JSON ones in camelCase.
namespace refgui::proto
{

// Sent in Hello; the backend answers with its own version.
constexpr int ProtocolVersion = 8;

// Written by ref-server to `<state dir>/instances/<pid>.json`.
struct InstanceInfo
{
	quint32 pid = 0;
	quint16 port = 0;
	QString bind;       // address the server listens on, e.g. 127.0.0.1 or 0.0.0.0
	qint64 startedAt = 0;
	QString token;      // clients must present it
};

struct ModelRef
{
	QString provider;
	QString model;
	std::optional<QString> variant{};
};

enum class TodoStatus
{
	Pending,
	InProgress,
	Completed,
	Cancelled,
};

struct Todo
{
	QString content;
	TodoStatus status;
};

struct ContextUsage
{
	quint64 used = 0;
	quint64 max = 0;
	quint64 recommend = 0;
	quint64 autoCompact = 0; // JSON: "auto"
};

struct Usage
{
	quint64 input = 0; // uncached
	quint64 output = 0;
	quint64 cacheRead = 0;
	quint64 cacheWrite = 0;
	quint64 reasoning = 0;
};

struct SessionStatus
{
	enum class State
	{
		Idle,
		Busy,              // waiting for or streaming an LLM response
		Running,           // executing tools
		WaitingPermission, // blocked on the user
		WaitingQuestion,   // blocked on the user's answer to a question
		Retrying,          // the LLM request failed and will be repeated at `nextAt`
		Compacting,
	};

	State state = State::Idle;
	// Retrying only.
	quint32 attempt = 0;
	qint64 nextAt = 0;
	QString error{};
};

// Session goal: optional inline text and/or attached files injected at the start of each context epoch.
struct SessionGoal
{
	QString text{};
	QStringList files{};

	bool isEmpty() const { return text.trimmed().isEmpty() && files.isEmpty(); }
	bool operator==(const SessionGoal&) const = default;
};

// Partial update to a session's goal (nullopt leaves the corresponding field unchanged).
struct GoalUpdate
{
	std::optional<QString> text{};
	std::optional<QStringList> files{};

	bool isEmpty() const { return !text.has_value() && !files.has_value(); }
	bool operator==(const GoalUpdate&) const = default;
};

struct SessionInfo
{
	QString id;
	QString name;
	QString title;
	QString agent;
	ModelRef model;
	QString cwd;
	qint64 createdAt = 0;
	qint64 updatedAt = 0;
	SessionStatus status;
	quint32 attached = 0; // frontends directly attached
	bool live = false;    // loaded in the backend, not only on disk
	std::optional<QString> parent{};
	bool mustReport = false;
	ContextUsage context{};
	QList<Todo> todos{};
	std::optional<qint64> busySince{}; // when the current run started
	std::optional<QString> lastError{}; // the last run ended with this error
	std::optional<qint64> pinnedAt{};   // epoch ms; nullopt when unpinned
	std::optional<qint64> closedAt{};   // epoch ms; nullopt while live or pre-v5
	std::optional<SessionGoal> goal{};
	bool isPinned() const { return pinnedAt.has_value(); }
};

struct HistoryPage
{
	QList<SessionInfo> sessions;
	int total = 0;
};
// Image bytes are left out of messages: `data` is empty and `id` names the image for GetImage.
struct ImageData
{
	QString mime;
	QString data; // base64
	std::optional<QString> id{};
	std::optional<quint64> size{};
};

// Snapshot of a session's goal injected into the first user prompt of an epoch.
struct GoalInjection
{
	QString text{};
	QList<ImageData> images{};
};

// A goal file read fresh from disk for preview (`GetGoalFile`).
struct GoalFileText
{
	QString path;
	quint64 bytes = 0;
	QString text;
};

struct GoalFileImage
{
	QString path;
	quint64 bytes = 0;
	ImageData image;
};

using GoalFileContent = std::variant<GoalFileText, GoalFileImage>;

// An image with its file name that was taken back: the removed prompt's images in the
// answer to RemoveQueued (and Undo), with their bytes.
struct NamedImage
{
	QString mime;
	QString data; // base64
	std::optional<QString> name{};
};

enum class ToolState
{
	Streaming,          // arguments still streaming from the model
	AwaitingPermission,
	Delayed,            // waiting out the configured delay
	Running,
	Done,
	Error,
	Denied,
	Cancelled,
};

bool isFinal(ToolState state);

struct TextPart
{
	QString text;
	qint64 time = 0;
};

struct ReasoningPart
{
	QString text;
	qint64 time = 0;
	std::optional<qint64> timeEnd{};
	QJsonValue providerData{};
};

struct ImagePart
{
	ImageData image;
	std::optional<QString> name{};
};

struct ToolPart
{
	QString callId;
	QString name;
	QString purpose{};
	QJsonValue input{}; // parsed arguments without `purpose`; null while streaming
	QString rawInput{}; // the argument JSON as streamed
	ToolState state = ToolState::Streaming;
	std::optional<QString> output{};
	QJsonValue meta{}; // structured extras for display, e.g. diff or exit code
	QList<ImageData> images{};
	qint64 time = 0;
	std::optional<qint64> timeEnd{};
	std::optional<qint64> runAt{}; // Delayed: when execution starts
	QJsonValue providerData{};
};

// A part type this client does not know. Kept so part indexes stay aligned.
struct UnknownPart
{
	QString type;
};

using Part = std::variant<TextPart, ReasoningPart, ImagePart, ToolPart, UnknownPart>;

enum class Role
{
	User,
	Assistant,
};

// Where a user-role message came from.
struct MessageSource
{
	enum class Kind
	{
		Human,
		Peer,       // another session's send_message
		Spawn,      // the prompt of the session that created this one
		Reminder,   // injected by the harness
		Compaction, // the summary that replaced older context
		Shell,      // output of a `!command`
		Instructions, // dynamically loaded subdirectory AGENTS.md / CLAUDE.md
	};

	Kind kind = Kind::Human;
	// Peer and Spawn.
	QString fromId{};
	QString fromName{};
	QString msgId{}; // Peer only
	QStringList paths{}; // Instructions only
};

struct Message
{
	QString id;
	Role role = Role::User;
	qint64 time = 0;
	std::optional<qint64> timeEnd{}; // assistant: when it finished
	MessageSource source{};
	QList<Part> parts{};
	std::optional<ModelRef> model{};
	std::optional<QString> agent{};
	std::optional<Usage> usage{};
	std::optional<QString> error{}; // the turn ended with this error or "aborted"
	std::optional<GoalInjection> goalContext{};
};

struct EditPreview
{
	QString diff;
	quint32 added = 0;
	quint32 removed = 0;
	bool truncated = false;

	bool operator==(const EditPreview&) const = default;
};

struct PermissionRequest
{
	QString sessionId;
	QString messageId;
	QString callId;
	QString tool;
	QString purpose;
	QJsonValue input;
	qint64 time = 0;
	std::optional<EditPreview> preview{};
};
struct QuestionOption
{
	QString label;
	QString description;
	bool isDefault = false; // preselected
};

struct Question
{
	QString question;
	QString header; // short, for the tab
	QList<QuestionOption> options;
	bool multiple = false;
	bool custom = true; // the user may type an answer of their own
};

// The model asks the user one or more questions and waits.
struct QuestionRequest
{
	QString sessionId;
	QString messageId;
	QString callId;
	QList<Question> questions;
	qint64 time = 0;
};

struct PartLayoutMeta
{
	QString kind; // "text" | "reasoning" | "image" | "tool"
	quint32 chars = 0;
	quint32 lines = 0;
	quint16 codeBlocks = 0;
	quint32 codeLines = 0;
	quint16 tables = 0;
	std::optional<QString> tool{};
	quint16 toolLines = 0;
	std::optional<quint32> width{};
	std::optional<quint32> height{};

	bool operator==(const PartLayoutMeta&) const = default;
};

struct MessageLayoutMeta
{
	quint64 seq = 0;
	QString id;
	Role role = Role::User;
	QString sourceKind; // "human" | "peer" | "spawn" | "reminder" | "compaction" | "shell" | "instructions"
	bool hasError = false;
	QList<PartLayoutMeta> parts{};

	bool operator==(const MessageLayoutMeta&) const = default;
};

struct StashMember
{
	QString sessionId;
	quint32 position = 0;
	SessionInfo info;
};

struct StashGroup
{
	QString id;
	QString name;
	bool locked = false;
	qint64 createdAt = 0;
	qint64 updatedAt = 0;
	QList<StashMember> members{};
};

struct SessionSnapshot
{
	SessionInfo info;
	QList<Message> messages; // the newest page
	bool moreBefore = false;
	quint64 totalMessages = 0;
	quint64 startSeq = 0;
	QList<MessageLayoutMeta> layoutMetas{};
	QList<PermissionRequest> pendingPermissions{};
	QList<QuestionRequest> pendingQuestions{};
	QList<Message> queued{};
	std::optional<quint64> lastCompactionSeq = std::nullopt;
};

struct Delta
{
	enum class Kind
	{
		Text,
		Reasoning,
		ToolInput,
	};

	Kind kind = Kind::Text;
	QString text;
};

// ---- Configuration and status ---------------------------------------------------------

struct AgentInfo
{
	QString name;
	QString description;
	std::optional<ModelRef> model{};
	bool creatable = false; // other sessions may create it
	bool canSpawn = false;  // it may create and close other sessions
	std::optional<QString> color{};
};

struct ModelInfo
{
	QString provider;
	QString providerName;
	QString id;
	QString name;
	quint64 context = 0;
	quint64 output = 0;
	bool images = false;
	bool reasoning = false;
	QStringList variants{};
};

// A user-defined slash command, expanded by the backend.
struct CommandInfo
{
	QString name;
	QString description;
	QString source; // "builtin", "config", "skill" or "mcp"
};

struct McpServerStatus
{
	QString name;
	QString status; // "connected", "connecting", "failed" or "disabled"
	std::optional<QString> error{};
	QStringList tools{}; // as exposed to the model: <server>_<tool>
};

struct ServerConfig
{
	QList<AgentInfo> agents;
	QString defaultAgent;
	QList<ModelInfo> models;
	QList<CommandInfo> commands;
	QList<QPair<QString, QString>> mcp{}; // name and status text
	QJsonValue tui{};
	QStringList warnings{};
};

constexpr int DefaultSubscriptionIntervalMinutes = 60;
constexpr int MinSubscriptionIntervalMinutes = 5;

struct ConfigSubscriptionInput
{
	std::optional<QString> name{};
	QString url;
	bool autoUpdate = false;
	int intervalMinutes = DefaultSubscriptionIntervalMinutes;
	std::optional<bool> updateOnStartup{};
};

struct ConfigSubscription
{
	std::optional<QString> name{};
	QString url;
	bool autoUpdate = false;
	int intervalMinutes = DefaultSubscriptionIntervalMinutes;
	bool updateOnStartup = false;
	std::optional<qint64> lastCheckedAt{};
	std::optional<qint64> lastUpdatedAt{};
	std::optional<QString> lastError{};
};

struct ConfigFileEntry
{
	QString file;
	bool active = false;
	bool exists = false;
	std::optional<QString> label{};
	QString summary;
	qint64 modifiedAt = 0;
	quint64 size = 0;
	bool isExternal = false;
	std::optional<ConfigSubscription> subscription{};
};

struct ConfigChange
{
	std::optional<QString> id{};
	QStringList path;
	QString kind;
	bool blocked = false;
};

struct SubscriptionEdits
{
	QString revision;
	QString status;
	QList<ConfigChange> changes;
};

struct ResetTarget
{
	bool all = false;
	QStringList ids{};
	QList<QStringList> draftPaths{};
};

struct ConfigResetPreview
{
	QString file;
	QString revision;
	QString rawText;
	QStringList releaseIds;
	QList<ConfigChange> changes;
};

struct ConfigFilesInfo
{
	QString configDir;
	QList<ConfigFileEntry> files;
	QString selectedFile;
	QString rawText;
	QJsonValue parsed;
	std::optional<QString> parseError{};
	QMap<QString, bool> envStatus{};
	bool hasJsoncOverride = false;
	std::optional<QString> envConfigOverride{};
	QStringList projectOverrides{};
	QStringList warnings{};
	std::optional<SubscriptionEdits> subscriptionEdits{};
};

struct ReloadConfigResult
{
	ServerConfig config;
	QStringList warnings{};
};

// The sub-directories (and optionally files) of `path` (an absolute, normalized path).
struct DirListing
{
	QString path;
	QStringList dirs;
	QStringList files{};
};

struct ShellCompletionItem
{
	QString value;
	QString description{};

	bool operator==(const ShellCompletionItem&) const = default;
};

// ---- Session events -----------------------------------------------------------------

struct InfoEvent
{
	SessionInfo info;
};
struct MessageEvent // a new message, or the whole replacement of one with the same id
{
	Message message;
};
struct PartEvent // part `index` of the message appended or replaced
{
	QString messageId;
	qsizetype index = 0;
	Part part;
};
struct DeltaEvent
{
	QString messageId;
	qsizetype index = 0;
	Delta delta;
};
struct RemovedEvent
{
	QString messageId;
};
struct ResetEvent // the whole history replaced; only the newest page
{
	QList<Message> messages;
	bool moreBefore = false;
	quint64 totalMessages = 0;
	quint64 startSeq = 0;
	QList<MessageLayoutMeta> layoutMetas{};
	std::optional<quint64> lastCompactionSeq = std::nullopt;
};
struct PermissionEvent
{
	PermissionRequest request;
};
struct PermissionResolvedEvent
{
	QString callId;
};
struct QuestionEvent
{
	QuestionRequest request;
};
struct QuestionResolvedEvent
{
	QString callId;
};
struct QueueEvent // every message still waiting for the next safe point
{
	QList<Message> messages;
};
struct ErrorEvent
{
	QString text;
};
struct CompactionStreamEvent
{
	bool reset = false;
	QString textDelta{};
	QString reasoningDelta{};
	std::optional<QString> model{};
	std::optional<QString> note{};
	bool done = false;
};
struct ClosedEvent
{
};

using SessionEvent = std::variant<InfoEvent,
                                  MessageEvent,
                                  PartEvent,
                                  DeltaEvent,
                                  RemovedEvent,
                                  ResetEvent,
                                  PermissionEvent,
                                  PermissionResolvedEvent,
                                  QuestionEvent,
                                  QuestionResolvedEvent,
                                  QueueEvent,
                                  ErrorEvent,
                                  CompactionStreamEvent,
                                  ClosedEvent>;
// ---- Server frames ------------------------------------------------------------------

struct ResponseFrame
{
	quint64 id = 0;
	bool ok = false;
	QJsonObject result{}; // empty when the request failed
	QString error{};      // set when it failed
	QString code{};       // optional machine-readable error code when it failed
};
struct EventFrame
{
	QString sessionId;
	SessionEvent event;
};
struct SessionsFrame // the live session list changed
{
	QList<SessionInfo> sessions;
};
struct ToastFrame
{
	enum class Level
	{
		Info,
		Warn,
		Error,
	};

	Level level = Level::Info;
	QString text;
};
struct NotifyFrame
{
	enum class Kind
	{
		Permission,
		TurnDone,
		TurnError,
		Question,
	};

	QString sessionId;
	Kind kind = Kind::Permission;
	QString sessionTitle;
	std::optional<QString> detail{};
};

struct ConfigChangedFrame
{
	QStringList warnings{};
};

struct GroupsChangedFrame
{
	QList<StashGroup> groups{};
};

struct HistoryChange
{
	enum class Kind
	{
		Upserted,
		Deleted,
		Pinned,
		Reload,
	};

	Kind kind = Kind::Reload;
	std::optional<SessionInfo> session{};
	QString sessionId{};
};

struct HistoryChangedFrame
{
	std::optional<HistoryChange> change{};
	std::optional<int> total{};
};

struct RestoreCandidate
{
	SessionInfo info;
	bool interrupted = false; // restoring also sends it a reminder and starts a turn
};

// The sessions that were open when ref-server last stopped.
struct RestoreOffer
{
	QList<RestoreCandidate> sessions{};
	std::optional<QString> viewed{}; // the session to open once they are restored
};

// `offer` is nullopt once it was answered or dropped; `restoredIds` came back with the answer.
struct RestoreOfferFrame
{
	std::optional<RestoreOffer> offer{};
	QStringList restoredIds{};
};

struct UpdateStatusInfo
{
	QString currentVersion;
	bool isReleaseBuild = false;
	std::optional<QString> releaseTarget{};
	std::optional<QString> latestVersion{};
	std::optional<QString> latestTag{};
	std::optional<QString> latestUrl{};
	bool latestPrerelease = false;
	bool hasUpdate = false;
	bool canApplyUpdate = false;
	std::optional<QString> cannotApplyReason{};
	QString phase{QStringLiteral("idle")}; // "idle" | "checking" | "downloading" | "verifying" | "extracting" | "applying" | "error"
	quint64 downloadedBytes = 0;
	std::optional<quint64> totalBytes{};
	std::optional<QString> error{};
	std::optional<qint64> checkedAt{};
	std::optional<QString> justUpdatedFrom{};

	bool operator==(const UpdateStatusInfo&) const = default;
};

struct ReleaseSummary
{
	QString tag;
	QString name;
	QString body;
	QString publishedAt;
	QString htmlUrl;
	bool prerelease = false;
	bool isCurrent = false;
	bool hasMatchingAsset = false;

	bool operator==(const ReleaseSummary&) const = default;
};

struct ReleaseListPage
{
	QList<ReleaseSummary> releases{};
	quint32 page = 1;
	std::optional<quint32> nextPage{};
	bool hasMore = false;
	bool includePrerelease = false;

	bool operator==(const ReleaseListPage&) const = default;
};

struct UpdateStatusFrame
{
	UpdateStatusInfo status;
};

struct UpdateApplyingFrame
{
	QString fromVersion;
	QString toVersion;
	bool relaunch = false;
};

using ServerFrame = std::variant<ResponseFrame, EventFrame, SessionsFrame, ToastFrame, NotifyFrame, ConfigChangedFrame, GroupsChangedFrame, HistoryChangedFrame, UpdateStatusFrame, UpdateApplyingFrame, RestoreOfferFrame>;

// ---- Results of requests --------------------------------------------------------------

struct HelloResult
{
	QString serverVersion;
	int protocol = 1; // older backends do not report it
	bool readonly = false;
	std::optional<RestoreOffer> restoreOffer{};
};

struct PromptResult
{
	bool queued = false; // the session was busy: the message waits for the next safe point
	QString messageId;
};

// RemoveQueued: `removed` is false when the message was delivered already.
struct RemovedPrompt
{
	bool removed = false;
	QString text{};
	QList<NamedImage> images{};
};

struct MessagesPage
{
	QList<Message> messages;
	bool moreBefore = false;
	quint64 startSeq = 0;
	quint64 endSeq = 0;
};

struct RetryNowResult
{
	bool retried = false;
};

struct RunToolNowResult
{
	bool ran = false;
};

struct StashGroupResult
{
	std::optional<StashGroup> group{};
	QList<StashGroup> groups{};
};

struct RestoreGroupResult
{
	QStringList restoredIds{};
	QList<StashGroup> groups{};
};

struct RestoreGroupMemberResult
{
	bool restored = false;
	QList<StashGroup> groups{};
};

// answer_restore: `failed` lists the sessions that could not be restored, and why.
struct RestoreFailure
{
	QString sessionId;
	QString name;
	QString error;
};

struct RestoreAnswer
{
	QStringList restoredIds{};
	QList<RestoreFailure> failed{};
};

struct ResolveSessionsResult
{
	QHash<QString, std::optional<QString>> resolved;
};

struct CheckUpdateResult
{
	UpdateStatusInfo status;
	std::optional<ReleaseListPage> catalog{};

	bool operator==(const CheckUpdateResult&) const = default;
};

} // namespace refgui::proto
