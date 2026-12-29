#pragma once

#include "client/endpoint.h"
#include "client/result.h"
#include "proto/types.h"

#include <QCoroTask>
#include <QHash>
#include <QJsonObject>
#include <QElapsedTimer>
#include <QObject>
#include <QTimer>
#include <QWebSocket>

#include <chrono>
#include <coroutine>
#include <expected>
#include <optional>

namespace refgui::client
{

// One WebSocket connection to ref-server, speaking the ref protocol.
//
// Requests are coroutines: they send a frame with a fresh id and resume, in the receive
// handler, with the response carrying that id. Everything else the backend sends is passed
// on in the order it arrived. A response is handled before the frame that follows it, so
// the snapshot an Attach returns is in place before the events that continue it.
//
// Closing the connection, or destroying the client, fails every request still waiting, and
// their coroutines run on right there. Close the client before destroying whatever those
// coroutines touch.
class ServerClient : public QObject
{
	Q_OBJECT

public:
	explicit ServerClient(QObject* parent = nullptr);
	~ServerClient() override;

	// Connects and says Hello. Gives up on the connection after `timeout`.
	// `notify` is what Hello tells the backend about the system notifications this connection shows.
	QCoro::Task<Result<proto::HelloResult>> open(Endpoint endpoint,
	                                             QString cwd,
	                                             std::chrono::milliseconds timeout,
	                                             QList<proto::NotifyFrame::Kind> notify = {},
	                                             std::optional<qint64> clientPid = std::nullopt,
	                                             QStringList relaunchArgs = {},
	                                             QString clientCwd = {});
	void close();
	bool isOpen() const;

	// A peer that vanishes without closing (a suspended or crashed machine, a dropped network)
	// leaves the connection open and its requests unanswered. So a connection that stays silent
	// for `pingAfter` gets a Ping, and one that stays silent for `deadAfter` is dropped, which
	// is reported as `closed` like any other end. `tick` is how often the silence is looked at.
	struct Heartbeat
	{
		std::chrono::milliseconds pingAfter{30000};
		std::chrono::milliseconds deadAfter{60000};
		std::chrono::milliseconds tick{5000};
	};
	void setHeartbeat(const Heartbeat& heartbeat);

	QCoro::Task<Result<proto::SessionInfo>> createSession(QString cwd,
	                                                      std::optional<QString> agent,
	                                                      std::optional<proto::ModelRef> model,
	                                                      std::optional<proto::SessionGoal> goal = std::nullopt);
	// `foreground` counts the attachment as the user's view of the session; a watcher only follows it.
	QCoro::Task<Result<proto::SessionSnapshot>> attach(QString sessionId,
	                                                   bool foreground = true,
	                                                   std::optional<int> limit = std::nullopt,
	                                                   std::optional<proto::GoalUpdate> goal = std::nullopt);
	QCoro::Task<Result<void>> detach(QString sessionId);
	QCoro::Task<Result<proto::ServerConfig>> getConfig(std::optional<QString> cwd = {});
	QCoro::Task<Result<proto::ReloadConfigResult>> reloadConfig(std::optional<QString> cwd = {});
	QCoro::Task<Result<proto::ConfigFilesInfo>> getConfigFiles(std::optional<QString> file = {}, std::optional<QString> cwd = {});
	QCoro::Task<Result<proto::ConfigResetPreview>> previewConfigReset(
	    QString file, QString expectedRevision, QString content, QStringList releaseIds, proto::ResetTarget target);
	QCoro::Task<Result<proto::ConfigFilesInfo>> saveConfigFile(QString file, QString content, std::optional<QString> cwd = {},
	    std::optional<QString> expectedRevision = {}, QStringList releaseIds = {});
	QCoro::Task<Result<proto::ConfigFilesInfo>> createConfigFile(std::optional<QString> label,
	                                                             bool cloneCurrent,
	                                                             std::optional<QString> content = {},
	                                                             std::optional<QString> cwd = {},
	                                                             std::optional<QString> file = {},
	                                                             std::optional<proto::ConfigSubscriptionInput> subscription = {});
	QCoro::Task<Result<proto::ConfigFilesInfo>> selectConfigFile(QString file, std::optional<QString> cwd = {});
	QCoro::Task<Result<proto::ConfigFilesInfo>> deleteConfigFile(QString file, std::optional<QString> cwd = {},
	    std::optional<QString> expectedRevision = {});
	QCoro::Task<Result<proto::ConfigFilesInfo>> setConfigSubscription(QString file,
	                                                                  std::optional<proto::ConfigSubscriptionInput> subscription,
	                                                                  std::optional<QString> cwd = {},
	    std::optional<QString> expectedRevision = {});
	QCoro::Task<Result<proto::ConfigFilesInfo>> refreshConfigSubscription(QString file, std::optional<QString> cwd = {});
	QCoro::Task<Result<QList<proto::SessionInfo>>> listSessions();
	// Persisted sessions, newest first; of every directory when `cwd` is empty.
	QCoro::Task<Result<QList<proto::SessionInfo>>> listHistory(QString cwd, int limit, QString creator = {}, QString query = {});
	QCoro::Task<Result<proto::HistoryPage>> listHistoryPage(QString cwd,
	                                                        int limit,
	                                                        int offset = 0,
	                                                        QString creator = {},
	                                                        QString query = {},
	                                                        bool excludeLive = false);
	QCoro::Task<Result<proto::ResolveSessionsResult>> resolveSessions(QStringList queries);
	// Subscribes to the events of every live session (split view). Answers with the live sessions.
	QCoro::Task<Result<QList<proto::SessionInfo>>> watchAll(bool enabled);
	QCoro::Task<Result<proto::PromptResult>> prompt(QString sessionId, QString text, QList<proto::ImageData> images = {});
	QCoro::Task<Result<proto::RemovedPrompt>> removeQueued(QString sessionId, QString messageId);
	// Without `messageId` the last human prompt. The answer holds its text and pictures.
	QCoro::Task<Result<proto::RemovedPrompt>> undo(QString sessionId, std::optional<QString> messageId);
	QCoro::Task<Result<void>> shell(QString sessionId, QString command);
	// Paths below `cwd` matching `query` (best first); directories end with "/".
	QCoro::Task<Result<QStringList>> listFiles(QString cwd, QString query, int limit);
	// The prompt text a user-defined slash command stands for.
	QCoro::Task<Result<QString>> expandCommand(QString name, QString args, QString cwd);
	QCoro::Task<Result<void>> setNotify(QList<proto::NotifyFrame::Kind> kinds);
	QCoro::Task<Result<void>> setFocus(bool focused, QStringList sessions);
	QCoro::Task<Result<void>> abort(QString sessionId);
	QCoro::Task<Result<void>> permissionReply(QString sessionId, QString callId, bool allow, bool always);
	// One list of answers per question, in order (empty: not answered); none dismisses the questions.
	QCoro::Task<Result<void>> questionReply(QString sessionId, QString callId, std::optional<QList<QStringList>> answers);

	// Session management. The ones that change the session answer with its new info.
	QCoro::Task<Result<proto::SessionInfo>> setModel(QString sessionId, proto::ModelRef model);
	QCoro::Task<Result<proto::SessionInfo>> setAgent(QString sessionId, QString agent);
	// No `variant` rotates to the model's next one.
	QCoro::Task<Result<proto::SessionInfo>> setVariant(QString sessionId, std::optional<QString> variant);
	QCoro::Task<Result<proto::SessionInfo>> rename(QString sessionId, QString name);
	QCoro::Task<Result<proto::SessionInfo>> setTitle(QString sessionId, QString title);
	QCoro::Task<Result<proto::SessionInfo>> setPinned(QString sessionId, bool pinned);
	QCoro::Task<Result<proto::SessionInfo>> setGoal(QString sessionId, std::optional<proto::SessionGoal> goal);
	QCoro::Task<Result<proto::SessionInfo>> setCwd(QString sessionId, QString path);
	QCoro::Task<Result<void>> compact(QString sessionId);
	QCoro::Task<Result<void>> closeSession(QString sessionId);
	QCoro::Task<Result<void>> deleteSession(QString sessionId);
	// The path the transcript was written to, on the backend's machine.
	QCoro::Task<Result<QString>> exportTranscript(QString sessionId, QString path);
	// `command` is peers, peers-name, peers-inbox or peers-outbox; answers with text to show.
	QCoro::Task<Result<QString>> peerCommand(QString sessionId, QString command, QString args);
	QCoro::Task<Result<QList<proto::McpServerStatus>>> mcpStatus(std::optional<QString> cwd);
	QCoro::Task<Result<proto::DirListing>> listDirs(QString path, std::optional<QString> cwd = {}, bool includeFiles = false);
	QCoro::Task<Result<QStringList>> listBinaries(QString query, std::optional<int> limit = {});
	QCoro::Task<Result<QList<proto::ShellCompletionItem>>> completeShell(QString cwd,
	                                                                     QString line,
	                                                                     std::optional<int> cursor = {},
	                                                                     std::optional<int> limit = {});
	// A page of messages before `before`, see Request::Messages.
	QCoro::Task<Result<proto::MessagesPage>> messages(QString sessionId, QString before, int limit);
	// A range of messages in [startSeq, endSeq).
	QCoro::Task<Result<proto::MessagesPage>> messagesRange(QString sessionId,
	                                                       quint64 startSeq,
	                                                       quint64 endSeq,
	                                                       std::optional<int> limit = {});
	QCoro::Task<Result<proto::ImageData>> getImage(QString sessionId, QString imageId);
	QCoro::Task<Result<proto::GoalFileContent>> getGoalFile(QString sessionId, QString messageId, QString callId, QString path);
	QCoro::Task<Result<proto::RetryNowResult>> retryNow(QString sessionId);
	QCoro::Task<Result<proto::RunToolNowResult>> runToolNow(QString sessionId, QString callId = {});
	QCoro::Task<Result<QList<proto::StashGroup>>> listGroups();
	QCoro::Task<Result<proto::StashGroupResult>> stashAll(std::optional<QString> name = {});
	QCoro::Task<Result<proto::StashGroupResult>> createGroup(std::optional<QString> name, QStringList sessionIds, bool stashLive);
	QCoro::Task<Result<QList<proto::StashGroup>>> renameGroup(QString groupId, QString name);
	QCoro::Task<Result<QList<proto::StashGroup>>> setGroupLocked(QString groupId, bool locked);
	QCoro::Task<Result<QList<proto::StashGroup>>> deleteGroup(QString groupId);
	QCoro::Task<Result<QList<proto::StashGroup>>> addToGroup(QString groupId,
	                                                          QString sessionId,
	                                                          std::optional<quint32> position = {},
	                                                          bool stashLive = true);
	QCoro::Task<Result<QList<proto::StashGroup>>> moveGroupMember(std::optional<QString> fromGroupId,
	                                                               QString toGroupId,
	                                                               QString sessionId,
	                                                               quint32 position,
	                                                               bool stashLive = true);
	QCoro::Task<Result<QList<proto::StashGroup>>> removeFromGroup(QString groupId, QString sessionId);
	QCoro::Task<Result<QList<proto::StashGroup>>> mergeGroups(QString sourceGroupId, QString targetGroupId);
	QCoro::Task<Result<proto::RestoreGroupResult>> restoreGroup(QString groupId);
	QCoro::Task<Result<proto::RestoreGroupMemberResult>> restoreGroupMember(QString groupId, QString sessionId);
	QCoro::Task<Result<proto::RestoreAnswer>> answerRestore(bool accept);
	QCoro::Task<Result<proto::UpdateStatusInfo>> getUpdateStatus();
	QCoro::Task<Result<proto::CheckUpdateResult>> checkUpdate(bool force = false, std::optional<bool> includePrerelease = std::nullopt);
	QCoro::Task<Result<proto::ReleaseListPage>> listReleases(std::optional<int> page = 1,
	                                                         std::optional<int> perPage = 10,
	                                                         std::optional<bool> includePrerelease = std::nullopt,
	                                                         std::optional<bool> summaryOnly = std::nullopt);
	QCoro::Task<Result<proto::ReleaseSummary>> getReleaseNotes(QString tag);
	QCoro::Task<Result<proto::UpdateStatusInfo>> applyUpdate(QString tag = {}, std::optional<bool> includePrerelease = std::nullopt);
	QCoro::Task<Result<proto::UpdateStatusInfo>> ackUpdated();
	QCoro::Task<Result<void>> shutdown();
signals:
	// Every frame but responses, in arrival order.
	void frameReceived(const refgui::proto::ServerFrame& frame);
	// The connection ended; `reason` is for the user.
	void closed(const QString& reason);

private:
	// Why the connection went: the reason we closed it for, else the peer's, else the socket error.
	QString disconnectReason() const;

	// Suspends the coroutine that awaits it until the response with its id arrives.
	struct ResponseAwaiter
	{
		ServerClient& client;
		quint64 id;
		bool configReply = false;
		std::coroutine_handle<> waiter{};
		std::optional<Result<QJsonObject>> result{};

		bool await_ready() const noexcept { return false; }
		void await_suspend(std::coroutine_handle<> handle);
		Result<QJsonObject> await_resume() { return std::move(*result); }
	};

	// Opens the socket and suspends the coroutine until it is connected (true), or it failed,
	// was closed by close() or timed out (false). Waiting on the socket's signals alone would leave
	// the coroutine suspended for good when the client is closed meanwhile.
	struct ConnectAwaiter
	{
		ServerClient& client;
		QUrl url;
		std::chrono::milliseconds timeout;

		bool await_ready();
		void await_suspend(std::coroutine_handle<> handle);
		bool await_resume() const noexcept { return client.m_connectOutcome; }
	};

	void finishConnecting(bool connected);

	QCoro::Task<Result<QJsonObject>> request(QJsonObject body);
	QCoro::Task<> ping();
	void onHeartbeat();
	void stopHeartbeat();
	void onTextMessage(const QString& text);
	void onDisconnected();
	void complete(quint64 id, Result<QJsonObject> result);
	void failPending(const QString& reason);

	QWebSocket m_socket;
	quint64 m_lastId = 0;
	QHash<quint64, ResponseAwaiter*> m_pending;
	QString m_closeReason; // set when we close it ourselves
	Heartbeat m_heartbeat;
	QTimer m_heartbeatTimer;
	QTimer m_connectTimer;
	std::coroutine_handle<> m_connectWaiter;
	bool m_connectOutcome = false;
	QElapsedTimer m_silence; // since the last message of the peer
	bool m_helloDone = false;
	bool m_pingOutstanding = false;
};

} // namespace refgui::client
