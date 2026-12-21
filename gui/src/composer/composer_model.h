#pragma once

#include "client/result.h"
#include "compose/completion_target.h"
#include "compose/prompt_draft.h"
#include "compose/prompt_history.h"
#include "composer/attachment_model.h"
#include "composer/completion_item_model.h"
#include "composer/file_model.h"
#include "composer/queue_model.h"
#include "session/session_controller.h"
#include "workspace/backend_config.h"

#include <QCoroTask>
#include <QObject>
#include <QPointer>
#include <QTimer>
#include <QUrl>
#include <QVariantList>
#include <QVariantMap>
#include <chrono>
#include <functional>
#include <optional>
namespace refgui::workspace
{
class SessionDirectory;
}

namespace refgui::composer
{

// The input box of one session, apart from how it is drawn: the prompt being written with its
// images, the `/`, `@` and `!` completion lists, the history behind Up and Down, the queued
// prompts, the labels for agent, model and variant, and the actions Enter and Esc stand for.
//
// The text area owns the editing; it tells this object what the text and the cursor are
// (edit(), moveCursor()), and shows `text` and `cursor` again when draftReplaced() says they
// were changed from here (history, a restored prompt, a new attachment).
//
// Slash commands are the window's: the view asks the command registry first and calls
// submit() for what is not a command.
class ComposerModel : public QObject
{
	Q_OBJECT
	Q_PROPERTY(QString text READ text NOTIFY draftChanged)
	Q_PROPERTY(int cursor READ cursor NOTIFY draftChanged)
	Q_PROPERTY(bool hasContent READ hasContent NOTIFY draftChanged)
	Q_PROPERTY(bool canUndo READ canUndo NOTIFY draftChanged)
	Q_PROPERTY(bool canRedo READ canRedo NOTIFY draftChanged)
	Q_PROPERTY(bool shellMode READ shellMode NOTIFY shellModeChanged)
	Q_PROPERTY(bool ready READ isReady NOTIFY readyChanged)
	Q_PROPERTY(QAbstractItemModel* attachments READ attachments CONSTANT)
	Q_PROPERTY(QAbstractItemModel* queue READ queue CONSTANT)
	Q_PROPERTY(int queueCount READ queueCount NOTIFY queueCountChanged)
	Q_PROPERTY(QAbstractItemModel* files READ files CONSTANT)
	Q_PROPERTY(QAbstractItemModel* completions READ completions CONSTANT)
	Q_PROPERTY(QString completionKind READ completionKind NOTIFY completionChanged)
	Q_PROPERTY(QString completionCommand READ completionCommand NOTIFY completionChanged)
	Q_PROPERTY(QString completionQuery READ completionQuery NOTIFY completionChanged)
	Q_PROPERTY(bool interruptArmed READ isInterruptArmed NOTIFY interruptArmedChanged)
	Q_PROPERTY(int interruptWindow READ interruptWindow WRITE setInterruptWindow NOTIFY interruptWindowChanged)
	Q_PROPERTY(QString agentName READ agentName NOTIFY labelsChanged)
	Q_PROPERTY(QString agentColor READ agentColor NOTIFY labelsChanged)
	Q_PROPERTY(int agentIndex READ agentIndex NOTIFY labelsChanged)
	Q_PROPERTY(QString modelName READ modelName NOTIFY labelsChanged)
	Q_PROPERTY(QString modelDescription READ modelDescription NOTIFY labelsChanged)
	Q_PROPERTY(QString variant READ variant NOTIFY labelsChanged)
	Q_PROPERTY(bool variantAvailable READ variantAvailable NOTIFY labelsChanged)
	Q_PROPERTY(QVariantList commandSpans READ commandSpans NOTIFY commandSpansChanged)

public:
	struct CommandSpan
	{
		qsizetype start = 0;
		qsizetype end = 0;
		QString name{};
		bool operator==(const CommandSpan&) const = default;
	};
	// All of them outlive the model.
	ComposerModel(const workspace::BackendConfig& config,
	              session::SessionController& controller,
	              compose::PromptHistory& history,
	              QObject* parent = nullptr,
	              const workspace::SessionDirectory* directory = nullptr);

	void setSessionDirectory(const workspace::SessionDirectory* directory);

	const QString& text() const { return m_draft.text(); }
	int cursor() const { return static_cast<int>(m_draft.cursor()); }
	bool hasContent() const { return !m_draft.isEmpty(); }
	bool canUndo() const { return m_draft.canUndo(); }
	bool canRedo() const { return m_draft.canRedo(); }
	bool shellMode() const { return m_draft.shellMode(); }
	// Prompts can be sent: the backend is reachable and the session is attached.
	bool isReady() const;
	QAbstractItemModel* attachments() { return &m_attachments; }
	QAbstractItemModel* queue() { return &m_queue; }
	int queueCount() const { return m_queue.rowCount(); }
	QAbstractItemModel* files() { return &m_files; }
	QAbstractItemModel* completions() { return &m_completions; }
	// "none", "command", "argument", "file", "shellCommand", "shellArg" or "shellPath".
	QString completionKind() const;
	QString completionCommand() const { return m_target.command; }
	QString completionQuery() const { return m_target.query; }
	bool isInterruptArmed() const { return m_interruptTimer.isActive(); }
	int interruptWindow() const { return static_cast<int>(m_interruptTimer.interval()); }
	void setInterruptWindow(int milliseconds);
	QString agentName() const;
	// The color the agent's configuration names, or empty; with the agent's place in the list
	// the view picks one from the palette.
	QString agentColor() const;
	// The agent's place in the config's agent list, NoAgentIndex while it is not there.
	static constexpr int NoAgentIndex = -1;
	int agentIndex() const;
	QString modelName() const;
	// Provider and model id, for a tooltip.
	QString modelDescription() const;
	// The variant in use, or empty.
	QString variant() const;
	// The model has variants to choose from.
	bool variantAvailable() const;
	QVariantList commandSpans() const;
	const QList<CommandSpan>& rawCommandSpans() const { return m_commandSpans; }
	Q_INVOKABLE void edit(const QString& text, int cursor);
	Q_INVOKABLE void moveCursor(int cursor);
	Q_INVOKABLE int snapCursor(int cursor, int previousCursor) const;
	Q_INVOKABLE QVariantMap expandSelection(int start, int end) const;
	Q_INVOKABLE bool deletePlaceholderAt(int cursor, bool backward);
	Q_INVOKABLE bool undo();
	Q_INVOKABLE bool redo();
	// Sends the prompt (or runs the shell line in shell mode). False when there is nothing to
	// send, an unknown `/foo` command was blocked, or the session is not ready.
	Q_INVOKABLE bool submit();
	// The view ran the draft as a slash command: remember it and empty the draft.
	Q_INVOKABLE void finishCommand();
	// Sends the prompt a user-defined command expands to.
	Q_INVOKABLE void runCustomCommand(const QString& name, const QString& args);

	// Up and Down in the prompt history. They return false when the key should do its normal
	// thing: move the cursor.
	Q_INVOKABLE bool historyPrevious();
	Q_INVOKABLE bool historyNext();

	// Takes a queued prompt back into the draft.
	Q_INVOKABLE void withdraw(int row);
	// Ctrl+C: empties the draft; a long one is kept in the history.
	Q_INVOKABLE void clearDraft();
	// Esc. Returns true when it did something: closed the list, left shell mode, or took part
	// in the double Esc that interrupts the running reply.
	Q_INVOKABLE bool escape();
	Q_INVOKABLE void leaveShell();

	// Explicitly opens completions (e.g. Tab on an empty `!` shell prompt or after Esc dismissed it).
	Q_INVOKABLE void triggerCompletion();
	// The `@` list entry `row` replaces the mention being typed; the command replaces the text.
	Q_INVOKABLE void acceptFile(int row);
	Q_INVOKABLE void completeCommand(const QString& name, bool appendSpace = true, bool isCustom = false);
	Q_INVOKABLE bool isStandaloneCommandTarget() const;
	Q_INVOKABLE bool acceptCompletionItem(int row, bool viaEnter = false);
	Q_INVOKABLE void dismissCompletion();

	// Ctrl+V: attaches an image from the clipboard, or the image file whose path or URL is
	// there. False when the clipboard holds something the text area should paste itself.
	Q_INVOKABLE bool pasteFromClipboard();
	Q_INVOKABLE bool canPaste() const;
	// Dropped files: attaches images and inserts paths of other local files. Returns how many were handled.
	Q_INVOKABLE int attachUrls(const QList<QUrl>& urls);
	Q_INVOKABLE void removeAttachment(int row);
public slots:
	// Puts a prompt that was taken back (undo) into the draft.
	void restoreDraft(const QString& text, const QList<refgui::proto::NamedImage>& images);

signals:
	// The text, the cursor or the attachments changed, by whoever.
	void draftChanged();
	// The text or the cursor was changed from this side; the text area shows them again.
	void draftReplaced();
	// The user typed in the input box (resets popup explicit selection).
	void userEdited();
	void shellModeChanged();
	void queueCountChanged();
	void readyChanged();
	void completionChanged();
	void interruptArmedChanged();
	void interruptWindowChanged();
	void labelsChanged();
	// The user asked to stop the running reply (the second Esc).
	void interruptRequested();
	// A prompt or shell line was handed to the backend.
	void sent();
	// Something the user asked for failed.
	void failed(const QString& text);
	// A remark for the window's toast; `level` is info, warn or error.
	void toastRequested(const QString& level, const QString& text);
	void commandSpansChanged();
private:
	// How long the typed `@` query rests before the files are asked for.
	static constexpr std::chrono::milliseconds FileSearchDelay{80};
	static constexpr std::chrono::milliseconds DirSearchDelay{60};
	static constexpr std::chrono::milliseconds BinarySearchDelay{50};
	static constexpr std::chrono::milliseconds ShellArgSearchDelay{50};
	static constexpr int FileLimit = 50;
	static constexpr int BinaryLimit = 50;
	static constexpr int ShellArgLimit = 50;
	static constexpr qsizetype MaxShellHistoryMatches = 10;
	// A draft this long goes to the history when it is thrown away with Ctrl+C.
	static constexpr qsizetype DiscardKeepLength = 20;
	static constexpr int DefaultInterruptWindow = 1500;

	struct DirCache
	{
		QString cwd{};
		QString dir{};
		bool includeFiles = false;
		QStringList dirs{};
		QStringList files{};
		bool valid = false;
	};

	struct BinaryCache
	{
		QString query{};
		QStringList binaries{};
		bool valid = false;
	};

	struct ShellArgCache
	{
		QString cwd{};
		QString linePrefix{};
		QList<proto::ShellCompletionItem> items{};
		bool valid = false;
	};

	bool isCompletionOpen() const;
	bool hasVisibleCompletion() const;
	void updateCompletion();
	void cancelFileSearch();
	void cancelDirSearch();
	void cancelBinarySearch();
	void cancelShellArgSearch();
	void updateArgCompletion();
	void updateVariantArgCompletion(const QString& query);
	void updateModelArgCompletion(const QString& query);
	void updateAgentArgCompletion(const QString& query);
	void updateSessionArgCompletion(const QString& query, bool closeMode);
	void updateGoalArgCompletion();
	void updatePathCompletion(bool includeFiles, bool isExport);
	void updateShellCommandCompletion();
	void updateShellArgCompletion();
	QList<CompletionEntry> buildPathEntries(const QString& typedPrefix,
	                                        const QString& leafPrefix,
	                                        const QStringList& dirs,
	                                        const QStringList& files,
	                                        bool includeFiles,
	                                        bool isExport,
	                                        QChar separator = u'/') const;
	QList<CompletionEntry> buildShellCommandEntries(const QString& query, const QStringList& binaries) const;
	QList<CompletionEntry> buildShellArgEntries(const QList<proto::ShellCompletionItem>& items) const;
	static constexpr qsizetype MaxUndoSnapshots = 200;
	bool isCustomCommandName(const QString& name) const;
	void emitCommandSpansIfChanged();
	void pushSpanUndo(const QList<CommandSpan>& snapshot);
	void clearSpanHistory();
	void applyTextWithSpanSync(const QString& nextText,
	                             qsizetype nextCursor,
	                             std::optional<CommandSpan> addedSpan = {},
	                             qsizetype replaceStart = -1,
	                             qsizetype replaceEnd = -1);
	void restoreDraftWithSpans(const QString& text,
	                           const QList<proto::NamedImage>& images,
	                           const QList<CommandSpan>& spans,
	                           bool shellMode = false);
	// The draft was changed from here: the text area must show it.
	void changeDraft();
	// The draft was edited in the text area, which already shows it.
	void draftEdited();
	void syncShellMode(bool wasShellMode);
	void restoreDraftWithMode(const QString& text, const QList<proto::NamedImage>& images, bool shellMode);
	void fillFromHistory(const QString& entry);
	int attachImageUrls(const QList<QUrl>& urls, bool reportOthers);
	void attachImage(proto::NamedImage image);
	void disarmInterrupt();
	// Awaits a request and emits failed() when it fails, after `onFailure`. False when the request
	// failed or the model was deleted meanwhile.
	template<typename T>
	QCoro::Task<bool> awaitAndReport(QCoro::Task<client::Result<T>> request, std::function<void()> onFailure = {});
	// With `restoreOnFailure` a prompt that was not accepted goes back into the draft.
	QCoro::Task<> sendPrompt(QString text, QList<proto::NamedImage> images, bool restoreOnFailure);
	QCoro::Task<> sendShell(QString command);
	QCoro::Task<> expandAndSend(QString name, QString args);
	QCoro::Task<> expandSpansAndSend(QString originalText, QList<CommandSpan> originalSpans, QList<proto::NamedImage> images);
	QCoro::Task<> removeQueued(QString messageId);
	QCoro::Task<> findFiles(QString query, quint64 serial);
	QCoro::Task<> findGoalFiles(QString query, quint64 serial);
	QCoro::Task<> findDirs(QString cwd, QString dir, bool includeFiles, quint64 serial);
	QCoro::Task<> findBinaries(QString query, quint64 serial);
	QCoro::Task<> findShellArg(QString linePrefix, int cursorInLine, QString query, quint64 serial);
	const proto::AgentInfo* agentInfo() const;
	const proto::ModelInfo* modelInfo() const;

	const workspace::BackendConfig& m_config;
	session::SessionController& m_controller;
	compose::PromptHistory& m_history;
	QPointer<const workspace::SessionDirectory> m_directory;
	compose::HistoryBrowser m_browser;
	compose::PromptDraft m_draft;
	QList<CommandSpan> m_commandSpans;
	QList<CommandSpan> m_lastEmittedCommandSpans;
	QList<QList<CommandSpan>> m_spanUndo;
	QList<QList<CommandSpan>> m_spanRedo;
	bool m_spanCoalescing = false;
	qsizetype m_spanCoalesceCursor = 0;
	bool m_forceShellEmpty = false;
	compose::CompletionTarget m_target;
	bool m_completionDismissed = false;
	AttachmentModel m_attachments;
	QueueModel m_queue;
	FileModel m_files;
	CompletionItemModel m_completions;
	QTimer m_fileTimer;
	std::optional<QString> m_fileQuery; // the query the list is for or is being fetched for
	quint64 m_fileSerial = 0;
	QString m_pendingGoalFileQuery;
	QStringList m_goalFileEarlier;
	bool m_fileSearchForGoal = false;
	QTimer m_dirTimer;
	std::optional<QString> m_dirKey;
	QString m_pendingDir;
	bool m_pendingIncludeFiles = false;
	quint64 m_dirSerial = 0;
	DirCache m_dirCache;
	QTimer m_binTimer;
	std::optional<QString> m_binQuery;
	quint64 m_binSerial = 0;
	BinaryCache m_binCache;
	QTimer m_shellArgTimer;
	std::optional<QString> m_shellArgPendingPrefix;
	int m_shellArgPendingCursor = 0;
	QString m_shellArgPendingQuery;
	quint64 m_shellArgSerial = 0;
	ShellArgCache m_shellArgCache;
	bool m_shellArgPathFallback = false;
	QTimer m_interruptTimer;
};

} // namespace refgui::composer
