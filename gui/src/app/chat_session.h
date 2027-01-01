// Adapted from an early version of LightBlueCube/qutie
#pragma once

#include "app/composer_model_type.h"
#include "app/question_prompt_type.h"
#include "client/backend.h"
#include "client/result.h"
#include "composer/composer_model.h"
#include "proto/todo_progress.h"
#include "session/question_prompt.h"
#include "session/session_controller.h"

#include <QCoroTask>
#include <QHash>
#include <QList>
#include <QObject>
#include <QQuickItem>
#include <QSet>
#include <QStringList>
#include <QTimer>
#include <QVariantList>
#include <QVariantMap>
#include <QtQmlIntegration>

#include <chrono>
#include <functional>
#include <optional>

// One session as the window shows it: the conversation and the actions on it. Workspace
// creates one for each session opened in the window and keeps it until the session is
// closed; while the session is not shown it is detached but keeps its state.
class ChatSession : public QObject
{
	Q_OBJECT
	QML_ELEMENT
	QML_UNCREATABLE("Created by Workspace.")
	Q_PROPERTY(QString sessionId READ sessionId CONSTANT)
	Q_PROPERTY(int imageGeneration READ imageGeneration CONSTANT)
	Q_PROPERTY(QAbstractItemModel* blocks READ blocks CONSTANT)
	Q_PROPERTY(bool busy READ isBusy NOTIFY busyChanged)
	Q_PROPERTY(bool activelyWorking READ isActivelyWorking NOTIFY activelyWorkingChanged)
	Q_PROPERTY(bool ready READ isReady NOTIFY readyChanged)
	Q_PROPERTY(bool previewsReady READ previewsReady NOTIFY readyChanged)
	Q_PROPERTY(QString statusText READ statusText NOTIFY statusTextChanged)
	Q_PROPERTY(QString title READ title NOTIFY titleChanged)
	Q_PROPERTY(QString displayTitle READ displayTitle NOTIFY titleChanged)
	Q_PROPERTY(refgui::composer::ComposerModel* composer READ composer CONSTANT)
	// What the session is doing: "idle", "thinking", "running", "waiting_permission", "waiting_question", "retrying" or "compacting".
	Q_PROPERTY(QString activity READ activity NOTIFY infoChanged)
	Q_PROPERTY(qint64 busySince READ busySince NOTIFY infoChanged) // epoch ms, 0 while idle
	Q_PROPERTY(int retryAttempt READ retryAttempt NOTIFY infoChanged)
	Q_PROPERTY(qint64 retryAt READ retryAt NOTIFY infoChanged) // epoch ms
	Q_PROPERTY(QString retryError READ retryError NOTIFY infoChanged)
	Q_PROPERTY(bool compactingActive READ isCompactingActive NOTIFY compactionStreamChanged)
	Q_PROPERTY(QString compactingText READ compactingText NOTIFY compactionStreamChanged)
	Q_PROPERTY(QString compactingReasoning READ compactingReasoning NOTIFY compactionStreamChanged)
	Q_PROPERTY(QString compactingModel READ compactingModel NOTIFY compactionStreamChanged)
	Q_PROPERTY(QString compactingNote READ compactingNote NOTIFY compactionStreamChanged)
	Q_PROPERTY(qint64 contextUsed READ contextUsed NOTIFY infoChanged)
	Q_PROPERTY(qint64 contextMax READ contextMax NOTIFY infoChanged)
	Q_PROPERTY(qint64 contextRecommend READ contextRecommend NOTIFY infoChanged)
	Q_PROPERTY(qint64 contextAuto READ contextAuto NOTIFY infoChanged)
	// The to-do list (SessionInfo.todos) as the status line shows it: done and total (cancelled items are in neither),
	// the item worked on, and all items as {content, status} with the status names of the todo tool.
	Q_PROPERTY(int todoDone READ todoDone NOTIFY infoChanged)
	Q_PROPERTY(int todoTotal READ todoTotal NOTIFY infoChanged)
	Q_PROPERTY(QString todoCurrent READ todoCurrent NOTIFY infoChanged) // empty when nothing is left to do
	Q_PROPERTY(QString todoCurrentStatus READ todoCurrentStatus NOTIFY infoChanged) // in_progress or pending
	Q_PROPERTY(QVariantList todoItems READ todoItems NOTIFY infoChanged)
	// All of it in one value, {items, done, total}, for a view that must not mix two moments of the list.
	Q_PROPERTY(QVariantMap todo READ todo NOTIFY infoChanged)
	Q_PROPERTY(bool moreBefore READ hasMoreBefore NOTIFY moreBeforeChanged)
	Q_PROPERTY(bool hasOlder READ hasMoreBefore NOTIFY windowChanged)
	Q_PROPERTY(bool hasNewer READ hasNewer NOTIFY windowChanged)
	Q_PROPERTY(bool loadingOlder READ isLoadingOlder NOTIFY loadingOlderChanged)
	Q_PROPERTY(bool loadingNewer READ isLoadingNewer NOTIFY loadingNewerChanged)
	Q_PROPERTY(bool jumping READ isJumping NOTIFY jumpingChanged)
	Q_PROPERTY(int pendingJumpSeq READ pendingJumpSeq NOTIFY pendingJumpSeqChanged)
	Q_PROPERTY(QString olderError READ olderError NOTIFY olderErrorChanged) // why the last older page did not load
	Q_PROPERTY(QString newerError READ newerError NOTIFY newerErrorChanged) // why the last newer page did not load
	Q_PROPERTY(int totalMessages READ totalMessages NOTIFY windowChanged)
	Q_PROPERTY(int loadedStart READ loadedStart NOTIFY windowChanged)
	Q_PROPERTY(int loadedEnd READ loadedEnd NOTIFY windowChanged)
	Q_PROPERTY(bool thinkingExpanded READ thinkingExpanded NOTIFY expansionChanged)
	Q_PROPERTY(bool detailsExpanded READ detailsExpanded NOTIFY expansionChanged)
	// The newest tool call waits out its start delay; Ctrl+Enter runs it now, Esc cancels it.
	Q_PROPERTY(bool lastToolDelayed READ lastToolDelayed NOTIFY toolsChanged)
	// Tool calls waiting for the user's permission, the oldest first.
	Q_PROPERTY(int permissionCount READ permissionCount NOTIFY toolsChanged)
	// The card for the model's question, if it asks one.
	Q_PROPERTY(refgui::session::QuestionPrompt* question READ question CONSTANT)
	// The keys may answer the question: it has been shown for PermissionGuard, and the card's text
	// field is not being typed in.
	Q_PROPERTY(bool answerKeysActive READ answerKeysActive NOTIFY answerChanged)

public:
	// `backend` is shared by all sessions of the window and outlives them.
	ChatSession(refgui::client::Backend& backend,
	            const refgui::workspace::BackendConfig& config,
	            QString sessionId,
	            QObject* parent = nullptr,
	            const refgui::workspace::SessionDirectory* directory = nullptr);

	const QString& sessionId() const { return m_sessionId; }
	int imageGeneration() const { return m_imageGeneration; }
	Q_INVOKABLE quint64 messageImageEpoch(const QString& imageId) const;
	qsizetype trackedMessageImageEpochCount() const { return m_messageImageEpochs.size(); }
	QString cwd() const { return m_controller.info().cwd; }
	bool isAttached() const { return m_controller.isAttached(); }
	bool isForeground() const { return m_controller.isForeground(); }
	// Shows the session's conversation: it replaces the model with the backend's snapshot.
	// A tile watches (`foreground` false); the session in the window's main view is in the foreground.
	QCoro::Task<refgui::client::Result<void>> attach(bool foreground,
	                                                 std::optional<refgui::proto::GoalUpdate> goal = std::nullopt,
	                                                 std::function<bool()> stillCurrent = {});
	QCoro::Task<refgui::client::Result<void>> detach();
	// The bytes of a picture of this session, e.g. an attachment or a tool's image.
	QCoro::Task<refgui::client::Result<QByteArray>> fetchImage(QString imageId);
	// Stays shown but no longer in the foreground (split view). Precondition: attached.
	QCoro::Task<refgui::client::Result<void>> background();
	// Attaches again when the reconnect left that to the restore offer; the task fails when the
	// backend refuses (SessionController::resumeDeferredReattach).
	QCoro::Task<refgui::client::Result<void>> resumeDeferredReattach() { return m_controller.resumeDeferredReattach(); }
	// The reconnect left the attach to the restore offer: the view is open, the backend does not
	// have the session live until it is attached again.
	bool isReattachDeferred() const { return m_controller.isReattachDeferred(); }
	// An attach is on its way (SessionController::isAttaching).
	bool isAttaching() const { return m_controller.isAttaching(); }
	bool isAttachingCurrent() const { return m_controller.isAttachingCurrent(); }
	quint64 attachGeneration() const { return m_controller.attachGeneration(); }

	QAbstractItemModel* blocks();
	// A reply is being produced or still being shown.
	bool isBusy() const;
	// The model or tools are actively producing output (excludes paused/waiting/retrying states).
	bool isActivelyWorking() const;
	// The backend is reachable and a session is open: prompts can be sent.
	bool isReady() const;
	bool previewsReady() const { return m_controller.previewsReady(); }
	// What the user should be told about this session: the last failure or a remark. Empty when all is well.
	QString statusText() const;
	QString title() const;
	QString displayTitle() const;
	const refgui::proto::SessionInfo& controllerInfo() const { return m_controller.info(); }
	// The input box of this session.
	refgui::composer::ComposerModel* composer() { return &m_composer; }
	QString activity() const;
	qint64 busySince() const;
	int retryAttempt() const;
	qint64 retryAt() const;
	QString retryError() const;
	bool isCompactingActive() const { return m_controller.isCompactingActive(); }
	const QString& compactingText() const { return m_controller.compactingText(); }
	const QString& compactingReasoning() const { return m_controller.compactingReasoning(); }
	const QString& compactingModel() const { return m_controller.compactingModel(); }
	const QString& compactingNote() const { return m_controller.compactingNote(); }
	qint64 contextUsed() const;
	qint64 contextMax() const;
	qint64 contextRecommend() const;
	qint64 contextAuto() const;
	int todoDone() const { return todoProgress().done; }
	int todoTotal() const { return todoProgress().total; }
	QString todoCurrent() const;
	QString todoCurrentStatus() const;
	QVariantList todoItems() const;
	QVariantMap todo() const;
	bool hasMoreBefore() const { return m_controller.hasMoreBefore(); }
	bool hasNewer() const { return m_controller.hasNewer(); }
	bool isLoadingOlder() const { return m_controller.isLoadingOlder(); }
	bool isLoadingNewer() const { return m_controller.isLoadingNewer(); }
	bool isJumping() const { return m_jumpInflight > 0; }
	int pendingJumpSeq() const { return m_pendingJumpSeq; }
	const QString& olderError() const { return m_olderError; }
	const QString& newerError() const { return m_newerError; }
	int totalMessages() const { return m_controller.totalMessages(); }
	int loadedStart() const { return m_controller.loadedStart(); }
	int loadedEnd() const { return m_controller.loadedEnd(); }
	bool thinkingExpanded() const;
	bool detailsExpanded() const;
	bool lastToolDelayed() const;
	int permissionCount() const;
	refgui::session::QuestionPrompt* question() { return &m_question; }
	bool answerKeysActive() const { return m_question.isActive() && m_guardPassed && !m_question.isEditing(); }

	// Precondition: !busy and `text` is not blank.
	Q_INVOKABLE void send(const QString& text);
	// Precondition: busy.
	Q_INVOKABLE void stop();
	// Immediately triggers the next retry attempt while retrying.
	Q_INVOKABLE void retryNow();
	// Answers a tool call that waits for permission.
	Q_INVOKABLE void permissionReply(const QString& callId, bool allow, bool always);
	// Starts the guard time again for what the user is asked now, if anything: the view calls it when this session
	// gets the keyboard (focus, zoom, being shown), so that a key meant for something else does not answer.
	Q_INVOKABLE void restartAnswerGuard();
	// Offers a key press to what the user is asked or a delayed tool call. For a question, the keys of
	// the card (QuestionPrompt::handleKey) apply once answerKeysActive() is true; for a permission
	// request, Ctrl+Enter / Ctrl+Shift+Enter / Esc answer immediately without a guard delay; for a
	// delayed tool call, Ctrl+Enter runs it now. Any other key returns false so the input box keeps it.
	Q_INVOKABLE bool answerKey(int key, const QString& text, int modifiers, bool autoRepeat);
	// The same as the Cancel and Run now buttons on a delayed tool call.
	Q_INVOKABLE void cancelDelayedTool();
	Q_INVOKABLE void runDelayedTool(const QString& callId = {});
	// Takes back a message of the user and everything after it; the text and pictures return to
	// the input box (draftRestored).
	Q_INVOKABLE void undo(const QString& messageId);
	// The same for the last message of the user.
	Q_INVOKABLE void undoLast();
	// Adds the page of messages before the oldest one.
	Q_INVOKABLE void loadOlder();
	// Adds the page of messages after the newest one in the window.
	Q_INVOKABLE void loadNewer();
	// Jumps to the 1-based message index, loading a centered window if needed.
	Q_INVOKABLE void jumpToMessage(int target1Based);
	// Jumps to the newest tail of the conversation.
	Q_INVOKABLE void jumpToLatest();
	Q_INVOKABLE void clearPendingJumpSeq(int seq = -2);
	void jumpToTarget(const QVariantMap& target);
	// Puts the text of a message on the clipboard.
	Q_INVOKABLE void copyMessage(const QString& messageId);
	// For the commands copy, thinking and details.
	Q_INVOKABLE void copyLastReply();
	Q_INVOKABLE void toggleReasoning();
	Q_INVOKABLE void toggleDetails();
	Q_INVOKABLE void setFollowing(bool following);
	void setMessageWindowSize(int size);
	Q_INVOKABLE int firstRowForSeq(int seq) const;
	Q_INVOKABLE int rowCountForSeq(int seq) const;
	Q_INVOKABLE int seqForRow(int row) const;
	Q_INVOKABLE QVariantList allImages() const;
	Q_INVOKABLE QString selectPreview(QQuickItem* view, const QString& token);
	bool previewSelected(const QString& ticket, const QString& imageId) const;
signals:
	void busyChanged();
	void activelyWorkingChanged();
	void readyChanged();
	void statusTextChanged();
	void titleChanged();
	void infoChanged();
	void compactionStreamChanged();
	void moreBeforeChanged();
	void windowChanged();
	void loadingOlderChanged();
	void loadingNewerChanged();
	void jumpingChanged();
	void olderErrorChanged();
	void newerErrorChanged();
	void expansionChanged();
	void toolsChanged();
	// answerKeysActive may have changed.
	void answerChanged();
	// The backend reported a problem with the session (an Error event).
	void errorReported(const QString& text);
	// Undo took a prompt back: its text and pictures, for the input box.
	void draftRestored(const QString& text, const QList<refgui::proto::NamedImage>& images);
	void aboutToTrimHead();
	void trimmedHead(int removedRows);
	void aboutToPrependPage();
	void prependedPage();
	void messagesEvicted(const QStringList& messageIds);
	void previewPartsEvicted(const QStringList& parts);
	void previewRetrying(const QString& imageId);
	// Non-Markdown images only. Empty after successful decoding; never contains RPC text.
	void attachmentResult(const QString& imageId, const QString& code);
	void jumpScrollRequested(int seq);
	void pendingJumpSeqChanged();

private:
	// How long a request or question is shown before the keys answer it: the user may still be typing.
	static constexpr std::chrono::milliseconds PermissionGuard{350};

	// Awaits a request of this session and shows its failure, after `onFailure`. False when the
	// request failed or the session was deleted meanwhile.
	template<typename T>
	QCoro::Task<bool> awaitAndReport(QCoro::Task<refgui::client::Result<T>> request, std::function<void()> onFailure = {});
	QCoro::Task<> sendPrompt(QString text);
	QCoro::Task<> sendAbort();
	QCoro::Task<> sendRetryNow();
	QCoro::Task<> sendRunDelayedTool(QString callId);
	QCoro::Task<> fetchOlder();
	QCoro::Task<> fetchNewer();
	QCoro::Task<> runJumpToMessage(int target1Based);
	QCoro::Task<> runJumpToTarget(refgui::session::MessageJumpTarget target);
	QCoro::Task<> runJumpToLatest();
	QCoro::Task<> sendUndo(std::optional<QString> messageId);
	QCoro::Task<> sendPermission(QString callId, bool allow, bool always);
	refgui::proto::TodoProgress todoProgress() const;
	void setFailure(const QString& text);
	void clearPageErrors();
	void beginJump();
	void endJump();
	QCoro::Task<> sendQuestionReply(QString callId, std::optional<QList<QStringList>> answers);
	// Answers the oldest permission request by the keys. Does nothing if a question is asked.
	void answerOldestPermission(bool allow, bool always);
	void syncQuestion();
	void trackAnswerTarget();
	bool permissionKey(int key, Qt::KeyboardModifiers held, bool autoRepeat);
	bool questionKey(int key, const QString& text, Qt::KeyboardModifiers held, bool autoRepeat);
	// The key press typed a printable character.
	static bool isTypedText(const QString& text);

	const refgui::proto::SessionInfo& effectiveInfo() const;
	QString m_sessionId;
	int m_imageGeneration = 0;
	mutable QHash<QString, quint64> m_messageImageEpochs;
	mutable quint64 m_nextImageEpoch = 1;
	refgui::session::SessionController m_controller;
	struct SelectedPreview
	{
		QString ticket;
		QString token;
	};
	QHash<QQuickItem*, SelectedPreview> m_previewViews;
	refgui::composer::ComposerModel m_composer;
	const refgui::workspace::SessionDirectory* m_directory = nullptr;
	std::optional<refgui::proto::SessionInfo> m_infoOverride;
	QString m_failure; // the last thing that went wrong, until the next action
	QString m_olderError;
	QString m_newerError;
	QSet<QString> m_repliedCalls; // permission requests that have an answer on its way
	refgui::session::QuestionPrompt m_question;
	QString m_guardedTarget; // what the guard timer runs for: the question's or the oldest request's call id, tagged
	QTimer m_permissionGuard;
	bool m_guardPassed = false;
	int m_jumpInflight = 0;
	int m_pendingJumpSeq = -2;
	std::optional<refgui::session::MessageJumpTarget> m_deferredJumpTarget;
	quint64 m_targetJumpSerial = 0;
	std::optional<quint64> m_activeTargetJumpSerial;
};
