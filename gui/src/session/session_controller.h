#pragma once

#include "client/backend.h"
#include "client/result.h"
#include "proto/types.h"
#include "session/conversation_feed.h"
#include "session/conversation_model.h"

#include <QCoroTask>
#include <QObject>
#include <QSet>

#include <functional>
#include <optional>
#include <type_traits>

namespace refgui::session
{

struct MessageJumpTarget
{
	std::optional<int> seq{};
	QString messageId{};
	QString toolMatchKind{};
	QString toolMatchNeedle{};
};

// One session on the backend: attaches to it, keeps the conversation model in step with
// its events, and sends the user's actions. Creating one per session is fine; nothing is
// shared between controllers.
//
// The conversation is only what the server says. A prompt is not echoed: the user's
// message shows when the server announces it.
class SessionController : public QObject
{
	Q_OBJECT
	Q_PROPERTY(bool busy READ isBusy NOTIFY busyChanged)
	Q_PROPERTY(bool turnInProgress READ isTurnInProgress NOTIFY turnInProgressChanged)
	Q_PROPERTY(bool activelyWorking READ isActivelyWorking NOTIFY activelyWorkingChanged)
	Q_PROPERTY(bool moreBefore READ hasMoreBefore NOTIFY moreBeforeChanged)
	Q_PROPERTY(bool hasOlder READ hasMoreBefore NOTIFY windowChanged)
	Q_PROPERTY(bool hasNewer READ hasNewer NOTIFY windowChanged)
	Q_PROPERTY(bool loadingOlder READ isLoadingOlder NOTIFY loadingOlderChanged)
	Q_PROPERTY(bool loadingNewer READ isLoadingNewer NOTIFY loadingNewerChanged)
	Q_PROPERTY(int totalMessages READ totalMessages NOTIFY windowChanged)
	Q_PROPERTY(int loadedStart READ loadedStart NOTIFY windowChanged)
	Q_PROPERTY(int loadedEnd READ loadedEnd NOTIFY windowChanged)
	Q_PROPERTY(bool compactingActive READ isCompactingActive NOTIFY compactionStreamChanged)
	Q_PROPERTY(QString compactingText READ compactingText NOTIFY compactionStreamChanged)
	Q_PROPERTY(QString compactingReasoning READ compactingReasoning NOTIFY compactionStreamChanged)
	Q_PROPERTY(QString compactingModel READ compactingModel NOTIFY compactionStreamChanged)
	Q_PROPERTY(QString compactingNote READ compactingNote NOTIFY compactionStreamChanged)

public:
	template<typename T>
	using Result = client::Result<T>;

	explicit SessionController(client::Backend& backend, QObject* parent = nullptr);

	ConversationModel& model() { return m_model; }
	const ConversationModel& model() const { return m_model; }
	const proto::SessionInfo& info() const { return m_info; }
	// Messages waiting for the next safe point, in delivery order: the server's word, from the
	// snapshot and Queue events. Prompts of the user can be withdrawn while they are here.
	const QList<proto::Message>& queued() const { return m_queued; }
	// Questions of the model that wait for the user's answer, oldest first: from the snapshot and
	// Question events, until a QuestionResolved event or dropQuestion().
	const QList<proto::QuestionRequest>& pendingQuestions() const { return m_questions; }
	// Empty until a session is attached.
	const QString& sessionId() const { return m_sessionId; }
	bool hasSession() const { return !m_sessionId.isEmpty(); }
	// The backend sends this session's events and the snapshot is in the model. False before
	// the first attach and after detach().
	bool isAttached() const { return m_attached; }
	bool previewsReady() const { return m_subscribed && m_attached && !isReadOnly(); }
	// The reconnect left the attach to the restore offer (resumeDeferredReattach).
	bool isReattachDeferred() const { return m_reattachDeferred; }
	// An attach is on its way (attach()): the backend makes the session live with it.
	bool isAttaching() const { return m_attachingCount > 0; }
	bool isAttachingCurrent() const { return m_inflightAttachGen != 0 && m_inflightAttachGen == m_attachGen; }
	quint64 attachGeneration() const { return m_attachGen; }
	bool isForeground() const { return m_attached && m_foreground; }
	// The session has work going on (an LLM response, tools, a question to the user).
	bool isBusy() const;
	// The user still sees a reply taking shape: busy, or streamed text not shown yet.
	bool isTurnInProgress() const;
	// The model or tools are actively producing output (excludes paused/waiting/retrying states).
	bool isActivelyWorking() const;
	// The backend is connected; connectionChanged() says when that may have changed.
	bool isConnected() const;
	bool isReadOnly() const { return m_backend.hello().readonly; }

	// The backend must be connected for all of these.
	QCoro::Task<Result<void>> create(QString cwd,
	                                 std::optional<QString> agent,
	                                 std::optional<proto::ModelRef> model,
	                                 std::optional<proto::SessionGoal> goal = std::nullopt);
	// `foreground` counts the attachment as the user's view of the session; a watcher follows
	// it without that. Attaching the session that is already attached only changes the mode:
	// the model is kept, so a tile can be zoomed without its conversation reloading.
	QCoro::Task<Result<void>> attach(QString sessionId,
	                                 bool foreground = true,
	                                 std::optional<proto::GoalUpdate> goal = std::nullopt,
	                                 std::function<bool()> stillCurrent = {});
	// Stops the events (unless a WatchAll is on) but keeps the model and the session id, so
	// the controller can attach again.
	QCoro::Task<Result<void>> detach();
	// Gives up the foreground but keeps following the session: the backend no longer counts
	// this window as attached, and the events come on through a WatchAll. Precondition: attached.
	QCoro::Task<Result<void>> background();
	// Attaches again after a reconnect that found the session offered for restore (see
	// Backend::isRestoreOffered), which attached nothing: the answer brought it back, or a
	// request for it needs it live (whenLive). Attaching loads it as it is and drops the offer.
	// Does nothing while no reattach waits or the session is not attached.
	QCoro::Task<Result<void>> resumeDeferredReattach();

	// Shows streamed text that is still waiting for its turn on screen.
	void showPendingNow() { m_feed.flush(); }

	// Older / newer messages exist outside the loaded sliding window.
	bool hasMoreBefore() const { return m_moreBefore || m_model.loadedStart() > 0; }
	bool hasNewer() const { return m_model.loadedEnd() < m_model.totalMessages(); }
	bool isLoadingOlder() const { return m_loadingOlder; }
	bool isLoadingNewer() const { return m_loadingNewer; }
	int totalMessages() const { return static_cast<int>(m_model.totalMessages()); }
	int loadedStart() const { return static_cast<int>(m_model.loadedStart()); }
	int loadedEnd() const { return static_cast<int>(m_model.loadedEnd()); }

	QCoro::Task<Result<void>> loadOlder();
	QCoro::Task<Result<void>> loadNewer();
	// Jumps to 1-based message `target1Based`. If in the window, requests scroll immediately;
	// otherwise fetches a centered page around it and resets the window.
	QCoro::Task<Result<void>> jumpToMessage(int target1Based);
	// Locates the message described by `target` (in window or via older layout metadata) and jumps to it.
	QCoro::Task<Result<void>> locateAndJump(MessageJumpTarget target);
	// Jumps to the newest tail of the conversation.
	QCoro::Task<Result<void>> jumpToLatest();
	bool isCompactingActive() const { return m_compactingActive; }
	const QString& compactingText() const { return m_compactingText; }
	const QString& compactingReasoning() const { return m_compactingReasoning; }
	const QString& compactingModel() const { return m_compactingModel; }
	const QString& compactingNote() const { return m_compactingNote; }
	void setFollowing(bool following);
	void setMessageWindowSize(qsizetype size);
	QCoro::Task<Result<proto::PromptResult>> send(QString text, QList<proto::ImageData> images = {});
	QCoro::Task<Result<void>> abort();
	QCoro::Task<Result<proto::RetryNowResult>> retryNow();
	QCoro::Task<Result<proto::RunToolNowResult>> runDelayedTool(QString callId = {});
	QCoro::Task<Result<void>> permissionReply(QString callId, bool allow, bool always);
	// One list of answers per question, in order (empty: not answered); none dismisses the questions. The
	// question stays pending until the backend reports it resolved.
	QCoro::Task<Result<void>> questionReply(QString callId, std::optional<QList<QStringList>> answers);
	// Forgets a pending question that was answered elsewhere.
	void dropQuestion(const QString& callId);
	// Takes back a human prompt and what followed (the last one without `messageId`); the answer
	// has the prompt's text and pictures. The conversation shrinks by a Reset event.
	QCoro::Task<Result<proto::RemovedPrompt>> undo(std::optional<QString> messageId);
	// Withdraws a queued prompt of the user; the answer has its text and pictures.
	QCoro::Task<Result<proto::RemovedPrompt>> removeQueued(QString messageId);
	// Runs a shell line in the session.
	QCoro::Task<Result<void>> runShell(QString command);
	// The files and directories under the session's directory that match `query`, at most `limit`.
	QCoro::Task<Result<QStringList>> listFiles(QString query, int limit);
	// The subdirectories (and optionally files) of `path` relative to the session's directory.
	QCoro::Task<Result<proto::DirListing>> listDirs(QString path, bool includeFiles = false);
	// Executables and shell builtins matching `query`, at most `limit`.
	QCoro::Task<Result<QStringList>> listBinaries(QString query, int limit);
	// Shell argument completions for `line` at `cursor` in the session's directory, at most `limit`.
	QCoro::Task<Result<QList<proto::ShellCompletionItem>>> completeShell(QString line,
	                                                                     std::optional<int> cursor = {},
	                                                                     std::optional<int> limit = {});
	// The prompt text of the user-defined command `name` with `args`, for the session's directory.
	QCoro::Task<Result<QString>> expandCommand(QString name, QString args);
	// The bytes of an image the backend holds for the session.
	QCoro::Task<Result<QByteArray>> fetchImage(QString imageId);

signals:
	void connectionChanged();
	void infoChanged();
	void busyChanged();
	void turnInProgressChanged();
	void activelyWorkingChanged();
	void queueChanged();
	void questionsChanged();
	void moreBeforeChanged();
	void windowChanged();
	void loadingOlderChanged();
	void loadingNewerChanged();
	void aboutToTrimHead();
	void trimmedHead(int removedRows);
	void aboutToPrependPage();
	void prependedPage();
	void messagesEvicted(const QStringList& messageIds);
	void previewPartsEvicted(const QStringList& parts);
	void jumpScrollRequested(int seq);
	void compactionStreamChanged();
	// The backend reported a problem with the session (an Error event).
	void errorReported(const QString& text);
	// Attaching again after a reconnect failed, e.g. because the session is gone.
	void reattachFailed(const QString& reason);

private:
	QCoro::Task<Result<void>> reattach();
	// Sends `request`, a call into the client, once the session is live on the backend: while its
	// reattach waits for the restore offer the backend would answer that it is not live, so the
	// session is attached first, which drops the offer.
	template<typename MakeRequest>
	auto whenLive(MakeRequest request) -> QCoro::Task<typename std::invoke_result_t<MakeRequest>::value_type>
	{
		const Result<void> attached = co_await resumeDeferredReattach();
		if(!attached)
		{
			co_return std::unexpected(attached.error());
		}
		co_return co_await request();
	}
	void adopt(const proto::SessionSnapshot& snapshot);
	void onFrame(const proto::ServerFrame& frame);
	void onEvent(const proto::SessionEvent& event);
	// Adds a question unless it is already asked.
	void addQuestion(const proto::QuestionRequest& request);
	void setInfo(const proto::SessionInfo& info);
	void setQueued(QList<proto::Message> messages);
	void setQuestions(QList<proto::QuestionRequest> questions);
	void setMoreBefore(bool moreBefore);
	void syncMoreBefore();
	void syncTurnState();
	void setLoadingOlder(bool loading);
	void setLoadingNewer(bool loading);
	void applyCompactionStream(const proto::CompactionStreamEvent& event);
	void clearCompactionStream();

	client::Backend& m_backend;
	ConversationModel m_model;
	ConversationFeed m_feed;
	QString m_sessionId;
	bool m_attached = false;
	bool m_subscribed = false; // unlike m_attached, never survives a disconnect
	bool m_foreground = true;
	bool m_reattachDeferred = false; // the reattach a reconnect left to resumeDeferredReattach()
	int m_attachingCount = 0; // attach() calls in flight
	quint64 m_attachGen = 0;
	quint64 m_inflightAttachGen = 0;
	proto::SessionInfo m_info;
	QList<proto::Message> m_queued;
	QList<proto::QuestionRequest> m_questions;
	bool m_moreBefore = false;
	bool m_lastMoreBefore = false;
	bool m_lastTurnInProgress = false;
	bool m_lastActivelyWorking = false;
	bool m_loadingOlder = false;
	bool m_loadingNewer = false;
	bool m_compactingActive = false;
	QString m_compactingText;
	QString m_compactingReasoning;
	QString m_compactingModel;
	QString m_compactingNote;
	bool m_following = true;
	quint64 m_pageGen = 0;
	QSet<QString> m_offWindowMessageIds;
	QList<proto::MessageLayoutMeta> m_olderMeta;
};

} // namespace refgui::session
