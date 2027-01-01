#pragma once

#include "app/chat_session.h"
#include "app/floating_ball_helper.h"
#include "app/tile_model.h"
#include "app/tile_stage.h"
#include "cli/launch_options.h"
#include "client/result.h"
#include "workspace/backend_config.h"
#include "workspace/command_registry.h"
#include "workspace/config_editor_controller.h"
#include "workspace/connection.h"
#include "workspace/session_directory.h"
#include "workspace/settings.h"
#include "workspace/stash_controller.h"
#include "workspace/toast_text.h"
#include <QCoroTask>
#include <QHash>
#include <QJSValue>
#include <QObject>
#include <QSet>
#include <QTimer>
#include <QVariantMap>
#include <QtQmlIntegration>

#include <functional>
#include <optional>
#include <type_traits>

class QJSEngine;
class QQmlEngine;

// Everything the window shows, above single sessions: the connection to the backend, the
// sessions opened in this window, which one is current, split view, and the window-wide
// actions (the commands). The one instance is created in main() and handed to QML as the
// singleton `Workspace`.
//
// Requests to the backend that need an answer on screen take a JavaScript callback
// `cb(ok, result)`; `result` is the reason when `ok` is false. Without a callback a failure
// is shown as a toast.
class Workspace : public QObject
{
	Q_OBJECT
	QML_ELEMENT
	QML_SINGLETON
	// Connection and the current session.
	Q_PROPERTY(ChatSession* current READ current NOTIFY currentChanged)
	Q_PROPERTY(QString currentId READ currentId NOTIFY currentChanged)
	Q_PROPERTY(QString connectionState READ connectionState NOTIFY connectionChanged)
	Q_PROPERTY(QString connectionText READ connectionText NOTIFY connectionChanged)
	Q_PROPERTY(QString failureText READ failureText NOTIFY failureTextChanged)
	Q_PROPERTY(QString cwd READ cwd NOTIFY cwdChanged)
	Q_PROPERTY(QString effectiveCwd READ effectiveCwd NOTIFY effectiveCwdChanged)
	Q_PROPERTY(QStringList visibleSessionIds READ visibleSessionIds NOTIFY visibleSessionIdsChanged)
	Q_PROPERTY(bool windowActive READ isWindowActive WRITE setWindowActive NOTIFY windowActiveChanged)
	Q_PROPERTY(int imageCacheGeneration READ imageCacheGeneration NOTIFY imageCacheGenerationChanged)
	// What the backend offers and the session lists.
	Q_PROPERTY(refgui::workspace::Settings* settings READ settings CONSTANT)
	Q_PROPERTY(double startupUiScale READ startupUiScale CONSTANT)
	Q_PROPERTY(refgui::workspace::BackendConfig* config READ config CONSTANT)
	Q_PROPERTY(refgui::workspace::ConfigEditorController* configEditor READ configEditor CONSTANT)
	Q_PROPERTY(refgui::workspace::StashController* stash READ stash CONSTANT)
	Q_PROPERTY(FloatingBallHelper* floatingBallHelper READ floatingBallHelper CONSTANT)
	Q_PROPERTY(QVariantList mcpServers READ mcpServers NOTIFY mcpServersChanged)
	Q_PROPERTY(refgui::workspace::SessionListModel* sessions READ sessions CONSTANT)
	Q_PROPERTY(refgui::workspace::SessionListModel* history READ history CONSTANT)
	// Live and persisted sessions in one list with a filter of its own, for the session picker.
	Q_PROPERTY(refgui::workspace::SessionListModel* sessionChoices READ sessionChoices CONSTANT)
	Q_PROPERTY(QVariantMap knownSessions READ knownSessions NOTIFY knownSessionsChanged)
	Q_PROPERTY(bool historyLoaded READ historyLoaded NOTIFY historyLoadedChanged)
	// The sessions the backend offers to bring back because they were open when it last stopped,
	// each as {name, interrupted}; empty when there is no offer.
	Q_PROPERTY(QVariantList restoreOffer READ restoreOffer NOTIFY restoreOfferChanged)
	// The answer to the offer is on its way; the card's buttons wait for it.
	Q_PROPERTY(bool restoreBusy READ isRestoreBusy NOTIFY restoreBusyChanged)
	Q_PROPERTY(QString historyCreatorFilter READ historyCreatorFilter NOTIFY historyFilterChanged)
	Q_PROPERTY(QString historyCreatorId READ historyCreatorId NOTIFY historyFilterChanged)
	Q_PROPERTY(QString historyCreatorLabel READ historyCreatorLabel NOTIFY historyFilterChanged)
	Q_PROPERTY(bool historyCurrentDir READ historyCurrentDir NOTIFY historyFilterChanged)
	Q_PROPERTY(QString historySearch READ historySearch NOTIFY historySearchChanged)
	// Split view.
	Q_PROPERTY(QAbstractItemModel* tiles READ tiles CONSTANT)
	Q_PROPERTY(TileStage* tileStage READ tileStage CONSTANT)
	Q_PROPERTY(bool splitView READ isSplitView NOTIFY splitViewChanged)
	Q_PROPERTY(QString splitFilter READ splitFilter NOTIFY splitFilterChanged)
	Q_PROPERTY(QString splitFilterLabel READ splitFilterLabel NOTIFY splitFilterChanged)
	Q_PROPERTY(QVariantList splitCreators READ splitCreators NOTIFY splitCreatorsChanged)
	Q_PROPERTY(QString focusedTileId READ focusedTileId NOTIFY focusedTileChanged)
	// The session in front: the focused tile's in split view, else the current one. What the sidebar marks and shows the to-do list of.
	Q_PROPERTY(ChatSession* frontSession READ frontSession NOTIFY frontSessionChanged)
	Q_PROPERTY(QString zoomedId READ zoomedId NOTIFY zoomedChanged)
	// Floating ball mode.
	Q_PROPERTY(bool floatingMode READ isFloatingMode WRITE setFloatingMode NOTIFY floatingModeChanged)
	// The dialog on screen: "" for none, else palette, settings, sessions, models, agents,
	// variants, help, mcp, peers, export, cd, new-in, close, rename, delete-history, stash or backend.
	Q_PROPERTY(QString dialog READ dialog NOTIFY dialogChanged)
	Q_PROPERTY(QVariantMap dialogArgs READ dialogArgs NOTIFY dialogChanged)
	// The backend.
	Q_PROPERTY(bool smoke READ isSmoke CONSTANT)
	Q_PROPERTY(bool backendLocal READ isBackendLocal NOTIFY backendChanged)
	Q_PROPERTY(bool protocolOutdated READ isProtocolOutdated NOTIFY backendChanged)
	Q_PROPERTY(bool readOnly READ isReadOnly NOTIFY readOnlyChanged)
	Q_PROPERTY(QString backendVersion READ backendVersion NOTIFY backendChanged)
	Q_PROPERTY(int protocolVersion READ protocolVersion NOTIFY backendChanged)
	Q_PROPERTY(int requiredProtocol READ requiredProtocol CONSTANT)
	Q_PROPERTY(bool canRestartBackend READ canRestartBackend NOTIFY backendChanged)
	Q_PROPERTY(QString backendUrl READ backendUrl NOTIFY backendChanged)
	Q_PROPERTY(QString maskedBackendToken READ maskedBackendToken NOTIFY backendChanged)
	Q_PROPERTY(QString backendSource READ backendSource NOTIFY backendChanged)
	Q_PROPERTY(QString editableBackendUrl READ editableBackendUrl NOTIFY backendChanged)
	Q_PROPERTY(bool hasEditableBackendToken READ hasEditableBackendToken NOTIFY backendChanged)
	Q_PROPERTY(QString maskedEditableBackendToken READ maskedEditableBackendToken NOTIFY backendChanged)
	// Built-in updater and release notes.
	Q_PROPERTY(QVariantMap updateStatus READ updateStatus NOTIFY updateStatusChanged)
	Q_PROPERTY(bool hasUpdate READ hasUpdate NOTIFY updateStatusChanged)
	Q_PROPERTY(bool canApplyUpdate READ canApplyUpdate NOTIFY updateStatusChanged)
	Q_PROPERTY(bool updateBusy READ updateBusy NOTIFY updateStatusChanged)
	Q_PROPERTY(bool updateChecking READ updateChecking NOTIFY updateStatusChanged)
	Q_PROPERTY(bool updateApplying READ isUpdateApplying NOTIFY updateApplyingChanged)
	Q_PROPERTY(QVariantList releases READ releases NOTIFY releasesChanged)
	Q_PROPERTY(bool releasesLoading READ releasesLoading NOTIFY releasesChanged)
	Q_PROPERTY(bool releasesIncludePrerelease READ releasesIncludePrerelease NOTIFY releasesChanged)
	Q_PROPERTY(QString releasesError READ releasesError NOTIFY releasesChanged)
	Q_PROPERTY(QVariantMap selectedReleaseDetail READ selectedReleaseDetail NOTIFY releaseDetailChanged)
	Q_PROPERTY(QString releaseDetailTag READ releaseDetailTag NOTIFY releaseDetailChanged)
	Q_PROPERTY(bool loadingReleaseDetail READ loadingReleaseDetail NOTIFY releaseDetailChanged)
	Q_PROPERTY(QString releaseDetailError READ releaseDetailError NOTIFY releaseDetailChanged)
public:
	// `settingsPath` is the file the settings are kept in.
	Workspace(refgui::cli::LaunchOptions options, QString settingsPath, QObject* parent = nullptr);
	~Workspace() override;

	// QML gets the instance given to setInstance().
	static void setInstance(Workspace* instance);
	static Workspace* instance();
	static Workspace* create(QQmlEngine* qmlEngine, QJSEngine* jsEngine);

	// The connection to the backend, which the notification center shares.
	refgui::workspace::Connection& connection() { return m_connection; }
	ChatSession* current() const { return m_current; }
	ChatSession* frontSession() { return session(m_frontId); }
	QString currentId() const;
	// "connecting", "starting", "connected" or "disconnected".
	QString connectionState() const;
	// What to tell the user about the connection. Empty while connected.
	QString connectionText() const;
	// Why the session could not be opened. Empty when all is well.
	QString failureText() const { return m_failure; }
	// The directory new sessions start in.
	const QString& cwd() const { return m_cwd; }
	// The active session's directory, or the window's cwd when no session is focused.
	QString effectiveCwd() const;
	// The sessions the user can see now: the current one, or every tile in split view.
	QStringList visibleSessionIds() const;
	// The window is in the foreground. Set by the window; the notification logic needs it with the above.
	bool isWindowActive() const { return m_windowActive; }
	void setWindowActive(bool active);
	int imageCacheGeneration() const { return m_imageCacheGeneration; }
	Q_INVOKABLE int snapshotImageCacheGeneration() const { return m_imageCacheGeneration; }

	refgui::workspace::Settings* settings() { return &m_settings; }
	double startupUiScale() const { return m_startupUiScale; }
	refgui::workspace::ConfigEditorController* configEditor() { return &m_configEditor; }
	refgui::workspace::BackendConfig* config() { return &m_config; }
	refgui::workspace::StashController* stash() { return &m_stash; }
	FloatingBallHelper* floatingBallHelper() { return &m_floatingBallHelper; }
	refgui::workspace::CommandRegistry* commands() { return &m_commands; }
	QVariantList mcpServers() const { return m_config.mcpServers(); }
	refgui::workspace::SessionListModel* sessions() { return &m_directory.live(); }
	refgui::workspace::SessionListModel* history() { return &m_directory.history(); }
	refgui::workspace::SessionListModel* sessionChoices() { return &m_directory.choices(); }
	QVariantMap knownSessions() const;
	bool historyLoaded() const { return m_directory.historyLoaded(); }
	QVariantList restoreOffer();
	bool isRestoreBusy() const { return m_restoreBusy; }
	const QString& historyCreatorFilter() const { return m_historyCreatorFilter; }
	const QString& historyCreatorId() const { return m_historyCreatorId; }
	QString historyCreatorLabel() const;
	bool historyCurrentDir() const { return m_settings.sidebarHistoryCurrentDir(); }
	const QString& historySearch() const { return m_historySearch; }
	QAbstractItemModel* tiles() { return &m_tiles; }
	TileStage* tileStage() { return &m_stage; }
	bool isSplitView() const { return m_split; }
	const QString& splitFilter() const { return m_splitFilter; }
	QString splitFilterLabel() const;
	QVariantList splitCreators() const;
	const QString& focusedTileId() const { return m_focusedTile; }
	const QString& zoomedId() const { return m_zoomed; }
	bool isFloatingMode() const { return m_floatingMode; }
	const QString& dialog() const { return m_dialog; }
	const QVariantMap& dialogArgs() const { return m_dialogArgs; }
	bool isSmoke() const { return m_options.smoke; }
	bool isBackendLocal() const;
	bool isProtocolOutdated() const;
	bool isReadOnly() const { return m_readOnly; }
	QString backendVersion() const { return m_connection.serverVersion(); }
	int protocolVersion() const { return m_connection.protocol(); }
	static constexpr int requiredProtocol() { return refgui::proto::ProtocolVersion; }
	// Restarting is only offered when no session would lose work.
	bool canRestartBackend() const;
	QString backendUrl() const;
	QString maskedBackendToken() const;
	QString backendSource() const;
	QString editableBackendUrl() const;
	bool hasEditableBackendToken() const;
	QString maskedEditableBackendToken() const;
	QVariantMap updateStatus() const;
	bool hasUpdate() const { return m_updateStatus.hasUpdate; }
	bool canApplyUpdate() const { return m_updateStatus.canApplyUpdate; }
	bool updateBusy() const;
	bool updateChecking() const;
	bool isUpdateApplying() const { return m_updateApplying; }
	const QVariantList& releases() const { return m_releases; }
	bool releasesLoading() const { return m_releasesLoading; }
	bool releasesIncludePrerelease() const { return m_releasesIncludePrerelease; }
	const QString& releasesError() const { return m_releasesError; }
	const QVariantMap& selectedReleaseDetail() const { return m_releaseDetail; }
	const QString& releaseDetailTag() const { return m_releaseDetailTag; }
	bool loadingReleaseDetail() const { return m_loadingReleaseDetail; }
	const QString& releaseDetailError() const { return m_releaseDetailError; }
	void setQuitOnUpdateApplying(bool quit) { m_quitOnUpdateApplying = quit; }
	// The chat session for `sessionId`, or null when not opened yet. Never creates or attaches.
	Q_INVOKABLE ChatSession* findSession(const QString& sessionId) const;
	// The chat session for `sessionId`, or null when not opened yet.
	Q_INVOKABLE ChatSession* session(const QString& sessionId);

	// Opens a session (live or from history) and makes it current. In split view it also gets the focus.
	Q_INVOKABLE void openSession(const QString& sessionId, const QVariantMap& target = {});
	// A new session in `cwd` (the window's directory when empty), made current.
	Q_INVOKABLE void newSession(const QString& cwd = {}, const QJSValue& cb = {});
	// Moves the open session to the background without closing it.
	Q_INVOKABLE void detachCurrent();
	// Closes the session, asking first in CloseDialog when the session is still working.
	Q_INVOKABLE void requestCloseSession(const QString& sessionId);
	// Closes the session unconditionally; its conversation stays in history.
	Q_INVOKABLE void closeSession(const QString& sessionId);
	// Removes the session from history for good.
	Q_INVOKABLE void deleteHistory(const QString& sessionId);
	Q_INVOKABLE void renameSession(const QString& sessionId, const QString& name, const QJSValue& cb = {});
	Q_INVOKABLE void setSessionPinned(const QString& sessionId, bool pinned, const QJSValue& cb = {});
	Q_INVOKABLE void moveRunningSession(const QString& sessionId, int toIndex);
	Q_INVOKABLE void restoreStashedSessionAt(const QString& groupId, const QString& sessionId, int targetIndex, bool pinned = false);
	// Restores (`accept`) or ignores the sessions of restoreOffer().
	Q_INVOKABLE void answerRestore(bool accept);
	Q_INVOKABLE void setSessionCwd(const QString& sessionId, const QString& path, const QJSValue& cb = {});
	Q_INVOKABLE void setModel(const QString& sessionId, const QString& provider, const QString& model, const QString& variant = {});
	Q_INVOKABLE void setAgent(const QString& sessionId, const QString& agent);
	// An empty variant rotates to the model's next one.
	Q_INVOKABLE void setVariant(const QString& sessionId, const QString& variant = {});
	// Back to the model's default (no variant).
	Q_INVOKABLE void clearVariant(const QString& sessionId);
	// The next (`direction` 1) or previous (-1) agent.
	Q_INVOKABLE void cycleAgent(const QString& sessionId, int direction);
	Q_INVOKABLE void compact(const QString& sessionId);
	Q_INVOKABLE void exportTranscript(const QString& sessionId, const QString& path, const QJSValue& cb);
	// `command` is peers, peers-name, peers-inbox or peers-outbox; `cb` gets the text to show.
	Q_INVOKABLE void peerCommand(const QString& sessionId, const QString& command, const QString& args, const QJSValue& cb);
	// Reads a bound goal file fresh from disk for preview; `cb` gets (ok, {kind, path, bytes, ...} | error).
	Q_INVOKABLE void fetchGoalFile(const QString& sessionId, const QString& messageId, const QString& callId, const QString& path, const QJSValue& cb);
	// The sub-directories (and optionally files) of `path`; `cb` gets {path, dirs, files}.
	Q_INVOKABLE void listDirs(const QString& path, const QJSValue& cb, const QString& cwd = {}, bool includeFiles = false);
	Q_INVOKABLE void reloadConfig(const QJSValue& cb = {});
	Q_INVOKABLE void refreshMcp() { if(!m_readOnly) m_config.refreshMcp(); }
	Q_INVOKABLE void refreshHistory() { if(!m_readOnly) m_directory.refreshHistory(true); }
	Q_INVOKABLE void setHistoryAtTop(bool atTop) { if(!m_readOnly) m_directory.setHistoryAtTop(atTop); }
	Q_INVOKABLE void setHistoryFilter(const QString& creatorFilter, bool currentDir, const QString& creatorId = {});
	Q_INVOKABLE void setHistorySearch(const QString& query);
	Q_INVOKABLE void filterHistoryByCreator(const QString& sessionId);

	Q_INVOKABLE void toggleSplit();
	Q_INVOKABLE void setSplitFilter(const QString& filter);
	Q_INVOKABLE void focusTile(const QString& sessionId);
	Q_INVOKABLE void zoomTile(const QString& sessionId);
	Q_INVOKABLE void unzoom();
	Q_INVOKABLE void setFloatingMode(bool floating);
	Q_INVOKABLE void activateFromNotification(const QString& sessionId);
	Q_INVOKABLE bool anySessionWorking() const;

	// The user picked a theme (system, light or dark). The window changes it under a crossfade
	// and then sets Settings.theme.
	Q_INVOKABLE void requestTheme(const QString& theme) { emit themeChangeRequested(theme); }
	// Shows a toast. `level` is info, warn or error.
	Q_INVOKABLE void showToast(const QString& level, const QString& text) { toast(level, text); }
	// The row of a live or listed session as a map (see SessionList), empty when unknown.
	Q_INVOKABLE QVariantMap info(const QString& sessionId) const { return m_directory.choices().get(sessionId); }
	Q_INVOKABLE void requestSessionResolution(const QString& query);

	Q_INVOKABLE void openDialog(const QString& id, const QVariantMap& args = {});
	Q_INVOKABLE void closeDialog();

	// Restarts the backend (stops it; the connection then starts a new one). Only when canRestartBackend.
	Q_INVOKABLE void restartBackend();
	Q_INVOKABLE bool isValidBackendUrl(const QString& url) const;
	Q_INVOKABLE bool switchBackend(const QString& url, const QString& token, bool saveAsDefault, bool keepExistingToken = false);
	Q_INVOKABLE void restoreDefaultBackend();
	Q_INVOKABLE QVariantList parseRichContent(const QString& markdown) const;
	Q_INVOKABLE void prepareUpdateDialog();
	Q_INVOKABLE void checkForUpdates(bool force = true);
	Q_INVOKABLE void checkForUpdatesWithPrerelease(bool force, bool includePrerelease);
	Q_INVOKABLE void loadReleases(bool force = false);
	Q_INVOKABLE void setReleasesIncludePrerelease(bool enabled);
	Q_INVOKABLE void loadReleaseNotes(const QString& tag);
	Q_INVOKABLE void applyUpdate(const QString& tag = {});
	Q_INVOKABLE void ackUpdated();
	void retranslate();

signals:
	void currentChanged();
	void connectionChanged();
	void failureTextChanged();
	void cwdChanged();
	void effectiveCwdChanged();
	void visibleSessionIdsChanged();
	void windowActiveChanged();
	void mcpServersChanged();
	void historyLoadedChanged();
	void restoreOfferChanged();
	void restoreBusyChanged();
	void knownSessionsChanged();
	void historyFilterChanged();
	void historySearchChanged();
	void splitViewChanged();
	void splitFilterChanged();
	void splitCreatorsChanged();
	void focusedTileChanged();
	void frontSessionChanged();
	// A session is about to be deleted; whoever shows it must let go first. It is no longer current.
	void sessionDropped(ChatSession* session);
	void sessionMessagesEvicted(const QString& sessionId, const QStringList& messageIds);
	void sessionPreviewPartsEvicted(const QString& sessionId, const QStringList& parts);
	void clearPreviewsRequested(const QString& sessionId);
	void clearImageCacheRequested();
	void imageCacheGenerationChanged();
	void zoomedChanged();
	void floatingModeChanged();
	void dialogChanged();
	void backendChanged();
	void readOnlyChanged();
	void updateStatusChanged();
	void updateApplyingChanged();
	void updateApplyingQuitRequested(const QString& fromVersion, const QString& toVersion, bool relaunch);
	void releasesChanged();
	void releaseDetailChanged();
	void themeChangeRequested(const QString& theme);
	// A message for the user that is not about one session. `level` is info, warn or error.
	void toastRequested(const QString& level, const QString& text);
	// The user asked for a new session in a folder of their choice; the window shows a folder dialog
	// (the backend is on this machine). A remote backend gets the `new-in` dialog instead.
	void newSessionFolderRequested();
	// The first session is open.
	void opened(const QString& sessionId);
	// The first session could not be opened.
	void openFailed(const QString& reason);

private:
	using Done = refgui::client::Result<void>;
	// What a request that was asked for with a callback tells: success, and the answer or the reason.
	using Reply = std::function<void(bool ok, const QVariant& payload)>;

	// Opening, closing and switching.
	QCoro::Task<> openFirstSession();
	QCoro::Task<Done> show(QString sessionId, std::optional<refgui::proto::GoalUpdate> goal = std::nullopt);
	QCoro::Task<> createAndShow(QString cwd, Reply reply);
	QCoro::Task<> closeTask(QString sessionId);
	QCoro::Task<> leaveCurrent(QString closedId);
	QCoro::Task<> backgroundInSplit(ChatSession* session);
	void handleGone(const QString& sessionId);
	void setCurrent(ChatSession* session);
	void setCwd(const QString& cwd);
	void syncConfigCwd();
	void applyHistoryFilter(bool refreshNow);
	void updateHistoryCreatorLabel();
	void updateHighlight();
	void onLiveChanged();
	void onRestoreOfferChanged(const QStringList& restoredIds, const QString& previousViewed);
	void preservePendingRestoreOrder(QStringList& order) const;
	void dropChat(const QString& sessionId);
	ChatSession& chat(const QString& sessionId);
	QString nameOf(const QString& sessionId) const;
	QString targetId(const QString& sessionId) const;
	void onBackendConnected();
	void setReadOnly(bool readOnly);
	QHash<QString, QString> collectLocalNames() const;
	void syncKnownSessionsFromDirectory();
	void rebuildKnownSessions(bool forceEmit = false);
	bool invalidateResolvedSessions();
	void flushSessionResolution();
	QCoro::Task<> runResolveSessions(QStringList batch, int generation);

	// Management requests.
	Reply wrap(const QJSValue& cb) const;
	void report(const Reply& reply, bool ok, const QVariant& payload);
	void toast(const QString& level, const QString& text);
	void toastCommandUnavailable();
	bool rejectIfReadOnly(const QJSValue& cb);
	// Toasts the error of a failed request; true when it failed.
	template<typename T>
	bool toastFailure(const refgui::client::Result<T>& result)
	{
		if(result)
		{
			return false;
		}
		toast(refgui::workspace::ToastLevel::Error, result.error());
		return true;
	}
	void toastFrom(const refgui::proto::ToastFrame& frame);
	void onConfigChanged(const QStringList& warnings);
	void toastWarnings(const QStringList& warnings);
	// Logs a failed detach or background of `sessionId`. The local state counts it as done
	// anyway, and with the connection gone the failure is expected, so that is not logged.
	static void logDropped(const refgui::client::Result<void>& result, QLatin1StringView action, const QString& sessionId);
	// Detaches `session` with nobody waiting for the answer; a failure is logged.
	static QCoro::Task<> detachUnwaited(ChatSession* session);
	template<typename T, typename OnOk>
	QCoro::Task<> perform(QCoro::Task<refgui::client::Result<T>> request, Reply reply, OnOk onOk);
	// Sends the request that `request` makes, a call into the directory, once the session is live on the
	// backend: while its reattach waits for the restore offer the backend would answer that it is
	// not live, so the session is attached first; that drops the offer (onRestoreOfferChanged
	// closes the views the answer never brings back). The request runs after an await, so once the
	// caller returned: `request` captures what it uses by value, and `this` for the directory.
	template<typename MakeRequest>
	auto whenLive(QString sessionId, MakeRequest request)
		-> QCoro::Task<typename std::invoke_result_t<MakeRequest>::value_type>
	{
		if(ChatSession* session = findSession(sessionId); session != nullptr && session->isReattachDeferred())
		{
			const refgui::client::Result<void> attached = co_await session->resumeDeferredReattach();
			if(!attached)
			{
				co_return std::unexpected(attached.error());
			}
		}
		co_return co_await request();
	}
	void exportTo(const QString& sessionId, const QString& path, Reply reply);
	void peerText(const QString& sessionId, const QString& command, const QString& args, Reply reply);

	// Split view and backend switching.
	QCoro::Task<> enterSplit();
	QCoro::Task<> leaveSplit(bool adoptZoomed = true, QString openId = {}, QVariantMap target = {});
	QCoro::Task<> attachTile(ChatSession* tile);
	static bool hasJumpTarget(const QVariantMap& target);
	QCoro::Task<> zoomTask(QString sessionId);
	QCoro::Task<> unzoomTask();
	bool isUnzooming(const QString& sessionId) const;
	void beginUnzooming(const QString& sessionId);
	void endUnzooming(const QString& sessionId);
	void syncTiles();
	void reorderTiles();
	void drainTileAttachQueue();
	QStringList backgroundTileIds() const;
	QStringList wantedTileIds() const;
	QStringList collectTileIds(bool applyFilter) const;
	void focusLiveSessionInSplit(const QString& sessionId, const QVariantMap& target = {});
	void setFocusedTile(const QString& sessionId);
	void applyBackendSwitch(refgui::client::Backend::Source source);
	// Built-in updater and graceful view save/restore.
	struct UpdateViewSnapshot
	{
		QString currentSessionId;
		QString focusedTileId;
		bool splitView = false;
		QString zoomedId;
		bool floatingMode = false;
	};
	QString effectiveCurrentVersion() const;
	void resetUpdateState();
	void resetReleasesState();
	void clearReleaseDetail();
	void fetchUpdateStatus();
	QCoro::Task<> runFetchUpdateStatus(int generation);
	void startCheckForUpdates(bool force, std::optional<bool> includePrerelease);
	QCoro::Task<> runCheckUpdate(bool force, std::optional<bool> includePrerelease, int generation);
	QCoro::Task<> runLoadReleases(std::optional<bool> includePrerelease, int generation);
	QCoro::Task<> runLoadReleaseNotes(QString tag, int generation);
	QCoro::Task<> runApplyUpdate(QString tag, std::optional<bool> includePrerelease, int generation);
	QCoro::Task<> runAckUpdated(int generation);
	QCoro::Task<> claimAndOpenPostUpdateReleaseNotes(QString fromVersion, QString toVersion, int generation);
	void applyUpdateStatus(const refgui::proto::UpdateStatusInfo& status, bool forceEmit = false);
	void applyReleasesCatalog(const refgui::proto::ReleaseListPage& page);
	void maybeAutoOpenPostUpdateReleaseNotes();
	void onUpdateApplying(const refgui::proto::UpdateApplyingFrame& applying);
	void saveUpdateViewSnapshot() const;
	void claimUpdateViewSnapshot();

	// Commands.
	void registerCommands();
	void updateCommandContext();
	void runOnSession(const QString& sessionId, void (ChatSession::*method)());
	QString currentEditableToken() const;
	void runCustomCommand(const QString& name, const QString& args, const QString& sessionId);
	std::optional<refgui::proto::SessionGoal> takeStartupGoal();
	std::optional<refgui::proto::GoalUpdate> takeStartupGoalUpdate();
	void runGoalCommand(const QString& sessionId, const QString& args);
	void applyGoal(const QString& sessionId, std::optional<refgui::proto::SessionGoal> goal, const QString& okText);

	refgui::cli::LaunchOptions m_options;
	QString m_cwd;
	refgui::workspace::Settings m_settings;
	double m_startupUiScale = refgui::workspace::Settings::DefaultUiScale;
	refgui::workspace::CommandRegistry m_commands;
	refgui::workspace::Connection m_connection;
	// Both handle Connection::connected before the workspace does: it connects to it in its body.
	refgui::workspace::SessionDirectory m_directory{m_connection};
	refgui::workspace::BackendConfig m_config{m_connection};
	refgui::workspace::ConfigEditorController m_configEditor{m_connection, m_config};
	refgui::workspace::StashController m_stash{m_connection, m_directory};
	FloatingBallHelper m_floatingBallHelper;
	QHash<QString, ChatSession*> m_chats;
	TileModel m_tiles;
	TileStage m_stage{&m_tiles};
	ChatSession* m_current = nullptr;
	QHash<QString, QString> m_seenLive; // sessions that were in the live list, with their directory; one that leaves it was closed
	QSet<QString> m_pinnedLive;
	QSet<QString> m_pendingRestoreOrderIds;
	QSet<QString> m_leaving; // closed sessions that the backend may still list; they must not come back
	QSet<QString> m_restoreDeferred; // open sessions that left the live list while offered for restore
	bool m_restoreBusy = false; // answer_restore is out
	QString m_failure;
	QVariantMap m_knownSessions;
	QHash<QString, QString> m_knownLocalNames;
	QHash<QString, std::optional<QString>> m_resolvedSessions;
	QSet<QString> m_resolvingSessions;
	QSet<QString> m_pendingResolveQueries;
	QTimer m_resolveBatchTimer;
	int m_resolveGeneration = 0;
	bool m_resolveUnsupported = false;
	QString m_dialog;
	QVariantMap m_dialogArgs;
	QString m_focusedTile;
	QString m_frontId; // the id behind frontSession
	QString m_zoomed;
	QSet<QString> m_tileAttaching;
	static constexpr int MaxConcurrentTileAttaches = 2;
	QStringList m_tileAttachQueue;
	QSet<QString> m_lastSplitRetained;
	QHash<QString, int> m_unzooming; // unzoomed sessions whose foreground the backend has not yet been told to give up
	QJSEngine* m_engine = nullptr;
	int m_showSerial = 0;
	quint64 m_zoomSerial = 0;
	bool m_split = false;
	QString m_splitFilter;
	bool m_floatingMode = false;
	bool m_started = false;
	bool m_windowActive = false;
	QString m_effectiveCwd;
	QString m_historyCreatorFilter;
	QString m_historyCreatorId;
	QString m_lastHistoryCreatorLabel;
	QString m_historySearch;
	bool m_updatingHistoryFilter = false;
	std::optional<refgui::client::Endpoint> m_temporaryBackend;
	bool m_cliRemoteSource = false;
	bool m_cliMockSource = false;
	bool m_startupGoalConsumed = false;
	refgui::proto::UpdateStatusInfo m_updateStatus;
	bool m_updateCheckInFlight = false;
	bool m_updateApplyInFlight = false;
	bool m_updateApplying = false;
	bool m_quitOnUpdateApplying = true;
	int m_updateGeneration = 0;
	bool m_postUpdateHandled = false;
	bool m_postUpdateClaimInFlight = false;
	QVariantList m_releases;
	bool m_releasesLoaded = false;
	bool m_releasesLoadedIncludePrerelease = false;
	bool m_releasesLoading = false;
	bool m_releasesLoadingIncludePrerelease = false;
	bool m_releasesIncludePrerelease = false;
	bool m_releasesUseDefaultFilter = true;
	QString m_releasesError;
	int m_releasesGeneration = 0;
	QVariantMap m_releaseDetail;
	QString m_releaseDetailTag;
	bool m_loadingReleaseDetail = false;
	QString m_releaseDetailError;
	int m_releaseDetailGen = 0;
	std::optional<UpdateViewSnapshot> m_pendingUpdateViewRestore;
	bool m_readOnly = false;
	int m_imageCacheGeneration = 1;
};
