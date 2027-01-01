#include "app/workspace.h"

#include "client/result.h"
#include "workspace/toast_text.h"

#include <QJSEngine>
#include <QLoggingCategory>
#include <QScopedValueRollback>
#include <QUrl>

#include <algorithm>
#include <utility>
using refgui::client::Result;
using namespace Qt::StringLiterals;

namespace
{

Q_LOGGING_CATEGORY(lcWorkspace, "refgui.app.workspace")

Workspace* theInstance = nullptr;

refgui::client::Backend::Source resolveInitialSource(const refgui::cli::LaunchOptions& options, const refgui::workspace::Settings& settings)
{
	if(std::holds_alternative<refgui::client::Backend::Mode::Shared>(options.source) && !settings.backendUrl().isEmpty())
	{
		const QUrl url(settings.backendUrl());
		if(url.isValid() && (url.scheme() == u"ws"_s || url.scheme() == u"wss"_s) && !url.host().isEmpty())
		{
			return refgui::client::Backend::Mode::Remote{{url, settings.backendToken()}};
		}
	}
	return options.source;
}

QString maskSecretToken(const QString& token)
{
	if(token.isEmpty())
	{
		return {};
	}
	if(token.size() <= 4)
	{
		return u"••••"_s;
	}
	return u"••••"_s + token.right(4);
}

bool isUnknownOpFailure(const refgui::client::Failure& failure)
{
	if(failure.code == u"unknown_op"_s)
	{
		return true;
	}
	const QString lower = failure.message.toLower();
	return lower.contains(u"unknown variant"_s) && lower.contains(u"resolve_sessions"_s);
}

constexpr QLatin1StringView GoalFileDialogId = "goal-file"_L1; // matches DialogId.goalFile

// The backend's error code once the restore offer is gone, e.g. answered from another front end.
const QString NoRestoreOfferCode = u"no_restore_offer"_s;

bool isDialogAllowedInReadOnly(const QString& dialog)
{
	return dialog == u"backend"_s || dialog == GoalFileDialogId;
}

} // namespace

Workspace::Workspace(refgui::cli::LaunchOptions options, QString settingsPath, QObject* parent)
	: QObject(parent)
	, m_options(std::move(options))
	, m_cwd(m_options.directory)
	, m_settings(std::move(settingsPath))
	, m_startupUiScale(m_settings.uiScale())
	, m_connection(resolveInitialSource(m_options, m_settings), m_cwd)
	, m_splitFilter(u"all"_s)
	, m_cliRemoteSource(std::holds_alternative<refgui::client::Backend::Mode::Remote>(m_options.source))
	, m_cliMockSource(std::holds_alternative<refgui::client::Backend::Mode::Mock>(m_options.source))
{
	m_resolveBatchTimer.setSingleShot(true);
	m_resolveBatchTimer.setInterval(0);
	connect(&m_resolveBatchTimer, &QTimer::timeout, this, &Workspace::flushSessionResolution);
	connect(this, &Workspace::clearImageCacheRequested, this, [this] {
		++m_imageCacheGeneration;
		QMetaObject::invokeMethod(this, &Workspace::imageCacheGenerationChanged, Qt::QueuedConnection);
	});
	connect(&m_connection, &refgui::workspace::Connection::stateChanged, this, [this] {
		setReadOnly(m_connection.isReadOnly());
		if(!m_connection.isConnected())
		{
			++m_showSerial;
			++m_zoomSerial;
			emit clearImageCacheRequested();
			const bool hadResolved = invalidateResolvedSessions();
			rebuildKnownSessions(hadResolved);
			resetReleasesState();
		}
		emit connectionChanged();
		emit backendChanged();
		updateCommandContext();
	});
	connect(&m_connection, &refgui::workspace::Connection::connected, this, &Workspace::onBackendConnected);
	connect(&m_connection, &refgui::workspace::Connection::toastReceived, this, &Workspace::toastFrom);
	connect(&m_connection, &refgui::workspace::Connection::configChangedReceived, this, &Workspace::onConfigChanged);
	connect(&m_connection, &refgui::workspace::Connection::updateStatusReceived, this, [this](const refgui::proto::UpdateStatusInfo& status) { applyUpdateStatus(status); });
	connect(&m_connection, &refgui::workspace::Connection::updateApplyingReceived, this, &Workspace::onUpdateApplying);
	connect(&m_directory, &refgui::workspace::SessionDirectory::liveChanged, this, &Workspace::onLiveChanged);
	connect(&m_connection.backend(), &refgui::client::Backend::restoreOfferChanged, this, &Workspace::onRestoreOfferChanged);
	connect(&m_directory, &refgui::workspace::SessionDirectory::historyLoadedChanged, this, [this] {
		emit historyLoadedChanged();
		rebuildKnownSessions(m_directory.historyLoaded());
	});
	connect(&m_directory, &refgui::workspace::SessionDirectory::historyUpdated, this, [this] {
		updateHistoryCreatorLabel();
		if(!m_directory.isUpdatingLive())
		{
			syncKnownSessionsFromDirectory();
			reorderTiles(); // the tiles group by ancestors only the history may know
		}
		emit splitCreatorsChanged();
		if(m_splitFilter != u"all"_s && m_splitFilter != u"user"_s)
		{
			emit splitFilterChanged();
		}
	});
	connect(&m_directory, &refgui::workspace::SessionDirectory::historyInvalidated, this, [this] {
		if(invalidateResolvedSessions())
		{
			rebuildKnownSessions(true);
		}
	});
	connect(&m_directory, &refgui::workspace::SessionDirectory::failed, this, [this](const QString& reason) { toast(refgui::workspace::ToastLevel::Error, reason); });
	connect(&m_config, &refgui::workspace::BackendConfig::changed, this, [this] {
		m_commands.setCustomCommands(m_config.config().commands);
	});
	connect(&m_config, &refgui::workspace::BackendConfig::mcpChanged, this, &Workspace::mcpServersChanged);
	connect(&m_config, &refgui::workspace::BackendConfig::failed, this, [this](const QString& reason) { toast(refgui::workspace::ToastLevel::Error, reason); });
	connect(&m_configEditor, &refgui::workspace::ConfigEditorController::toastRequested, this, &Workspace::toast);
	connect(&m_stash, &refgui::workspace::StashController::toastRequested, this, &Workspace::toast);
	connect(&m_stash, &refgui::workspace::StashController::restoreGroupMemberFinished, this, [this](const QString& sessionId, bool restored) {
		if(restored || m_seenLive.contains(sessionId))
		{
			return;
		}
		if(!m_pendingRestoreOrderIds.remove(sessionId))
		{
			return;
		}
		QStringList order = m_settings.sidebarRunningOrder();
		if(order.removeAll(sessionId) > 0)
		{
			m_settings.setSidebarRunningOrder(order);
		}
	});
	connect(&m_settings, &refgui::workspace::Settings::saveFailed, this, [this](const QString& reason) {
		toast(refgui::workspace::ToastLevel::Warn, tr("Could not save the settings: %1").arg(reason));
	});
	connect(&m_commands, &refgui::workspace::CommandRegistry::unavailable, this, [this] { toastCommandUnavailable(); });

	connect(&m_settings, &refgui::workspace::Settings::sidebarRunningOrderChanged, this, [this] {
		m_directory.setLiveOrder(m_settings.sidebarRunningOrder());
	});
	m_directory.setLiveOrder(m_settings.sidebarRunningOrder());

	m_historyCreatorFilter = m_settings.sidebarHistoryCreatorFilter();
	connect(&m_settings, &refgui::workspace::Settings::sidebarHistoryCreatorFilterChanged, this, [this] {
		if(m_updatingHistoryFilter)
		{
			return;
		}
		m_historyCreatorFilter = m_settings.sidebarHistoryCreatorFilter();
		m_historyCreatorId.clear();
		m_lastHistoryCreatorLabel.clear();
		applyHistoryFilter(true);
		emit historyFilterChanged();
	});
	connect(&m_settings, &refgui::workspace::Settings::sidebarHistoryCurrentDirChanged, this, [this] {
		if(m_updatingHistoryFilter)
		{
			return;
		}
		applyHistoryFilter(true);
		emit historyFilterChanged();
	});

	connect(&m_settings, &refgui::workspace::Settings::messageWindowSizeChanged, this, [this] {
		const int size = m_settings.messageWindowSize();
		for(ChatSession* chatSession : std::as_const(m_chats))
		{
			if(chatSession != nullptr)
			{
				chatSession->setMessageWindowSize(size);
			}
		}
	});

	m_effectiveCwd = m_cwd;
	m_config.setCwd(m_effectiveCwd);
	applyHistoryFilter(false);
	registerCommands();
	if(!m_options.smoke)
	{
		claimUpdateViewSnapshot();
	}
	m_connection.start();
	rebuildKnownSessions();
}

// Closing the connection fails every request that is out and so resumes the coroutines waiting for them
// (leaving split view, closing a session, a session's attach...). They run to their end at once, since a closed
// client answers new requests with an error, and they need the sessions and the other members alive. So the
// connection closes first; nothing can resume after it. The sessions refer to the backend, which is a member
// and goes before the children do, so they are deleted here.
Workspace::~Workspace()
{
	invalidateResolvedSessions();
	m_connection.shutdown();
	qDeleteAll(findChildren<ChatSession*>(Qt::FindDirectChildrenOnly));
}

void Workspace::setInstance(Workspace* instance)
{
	theInstance = instance;
}

Workspace* Workspace::instance()
{
	return theInstance;
}

Workspace* Workspace::create(QQmlEngine*, QJSEngine* jsEngine)
{
	Q_ASSERT(theInstance != nullptr);
	QJSEngine::setObjectOwnership(theInstance, QJSEngine::CppOwnership);
	theInstance->m_engine = jsEngine;
	return theInstance;
}

QString Workspace::currentId() const
{
	return m_current == nullptr ? QString() : m_current->sessionId();
}

QVariantMap Workspace::knownSessions() const
{
	return m_knownSessions;
}

QHash<QString, QString> Workspace::collectLocalNames() const
{
	QHash<QString, QString> names;
	for(const refgui::proto::SessionInfo& info : m_directory.allSessions())
	{
		if(!info.id.isEmpty())
		{
			names.insert(info.id, info.name.trimmed());
		}
	}
	return names;
}

void Workspace::syncKnownSessionsFromDirectory()
{
	QHash<QString, QString> localNames = collectLocalNames();
	bool hadResolved = false;
	if(localNames != m_knownLocalNames)
	{
		m_knownLocalNames = std::move(localNames);
		hadResolved = invalidateResolvedSessions();
	}
	rebuildKnownSessions(hadResolved);
}

void Workspace::rebuildKnownSessions(bool forceEmit)
{
	QVariantMap ids;
	QVariantMap labels;
	QHash<QString, int> liveCounts;
	QHash<QString, QString> liveIds;
	QHash<QString, int> persistedCounts;
	QHash<QString, QString> persistedIds;
	QSet<QString> allNames;
	for(const refgui::proto::SessionInfo& info : m_directory.allSessions())
	{
		if(info.id.isEmpty())
		{
			continue;
		}
		ids.insert(info.id, true);
		if(info.live || !labels.contains(info.id))
		{
			labels.insert(info.id, refgui::workspace::SessionListModel::displayTitleFor(info));
		}
		const QString name = info.name.trimmed();
		if(name.isEmpty())
		{
			continue;
		}
		allNames.insert(name);
		if(info.live)
		{
			liveCounts[name] += 1;
			liveIds[name] = info.id;
		}
		else
		{
			persistedCounts[name] += 1;
			persistedIds[name] = info.id;
		}
	}
	QVariantMap names;
	QSet<QString> ambiguousLiveNames;
	for(const QString& name : std::as_const(allNames))
	{
		const int liveCount = liveCounts.value(name, 0);
		if(liveCount == 1)
		{
			names.insert(name, liveIds.value(name));
		}
		else if(liveCount > 1)
		{
			ambiguousLiveNames.insert(name);
		}
		else if(persistedCounts.value(name, 0) == 1)
		{
			names.insert(name, persistedIds.value(name));
		}
	}
	for(auto it = m_resolvedSessions.cbegin(); it != m_resolvedSessions.cend(); ++it)
	{
		if(!it.value().has_value() || it.value()->isEmpty())
		{
			continue;
		}
		const QString& query = it.key();
		const QString& resolvedId = *it.value();
		ids.insert(resolvedId, true);
		if(query != resolvedId && !ambiguousLiveNames.contains(query) && !names.contains(query))
		{
			names.insert(query, resolvedId);
		}
	}
	const QVariantMap next{
		{u"ids"_s, ids},
		{u"names"_s, names},
		{u"labels"_s, labels},
	};
	if(next != m_knownSessions || forceEmit)
	{
		m_knownSessions = next;
		emit knownSessionsChanged();
	}
}

void Workspace::requestSessionResolution(const QString& query)
{
	const QString trimmed = query.trimmed();
	if(trimmed.isEmpty() || m_readOnly || m_resolveUnsupported || !m_connection.isConnected() || !m_directory.historyLoaded())
	{
		return;
	}
	const QVariantMap ids = m_knownSessions.value(u"ids"_s).toMap();
	const QVariantMap names = m_knownSessions.value(u"names"_s).toMap();
	if(ids.value(trimmed).toBool() || !names.value(trimmed).toString().isEmpty())
	{
		return;
	}
	if(m_resolvedSessions.contains(trimmed) || m_resolvingSessions.contains(trimmed) || m_pendingResolveQueries.contains(trimmed))
	{
		return;
	}
	m_pendingResolveQueries.insert(trimmed);
	if(!m_resolveBatchTimer.isActive())
	{
		m_resolveBatchTimer.start();
	}
}

void Workspace::flushSessionResolution()
{
	if(m_readOnly || m_resolveUnsupported || !m_connection.isConnected() || m_pendingResolveQueries.isEmpty())
	{
		return;
	}
	const QVariantMap ids = m_knownSessions.value(u"ids"_s).toMap();
	const QVariantMap names = m_knownSessions.value(u"names"_s).toMap();
	const auto alreadyKnown = [&ids, &names, this](const QString& query) {
		return ids.value(query).toBool()
		       || !names.value(query).toString().isEmpty()
		       || m_resolvedSessions.contains(query)
		       || m_resolvingSessions.contains(query);
	};
	constexpr int MaxBatchSize = 100;
	QStringList batch;
	batch.reserve(std::min<qsizetype>(MaxBatchSize, m_pendingResolveQueries.size()));
	for(auto it = m_pendingResolveQueries.begin(); it != m_pendingResolveQueries.end() && batch.size() < MaxBatchSize;)
	{
		const QString query = *it;
		it = m_pendingResolveQueries.erase(it);
		if(alreadyKnown(query))
		{
			continue;
		}
		batch.append(query);
		m_resolvingSessions.insert(query);
	}
	std::ranges::sort(batch);
	if(!m_pendingResolveQueries.isEmpty() && !m_resolveBatchTimer.isActive())
	{
		m_resolveBatchTimer.start();
	}
	if(!batch.isEmpty())
	{
		runResolveSessions(std::move(batch), m_resolveGeneration);
	}
}

QCoro::Task<> Workspace::runResolveSessions(QStringList batch, int generation)
{
	const QPointer<Workspace> self(this);
	const Result<refgui::proto::ResolveSessionsResult> result = co_await m_connection.backend().client().resolveSessions(batch);
	if(!self || generation != self->m_resolveGeneration)
	{
		co_return;
	}
	for(const QString& query : batch)
	{
		self->m_resolvingSessions.remove(query);
	}
	if(!result)
	{
		if(isUnknownOpFailure(result.error()))
		{
			self->m_resolveUnsupported = true;
			self->m_pendingResolveQueries.clear();
			self->m_resolveBatchTimer.stop();
		}
		co_return;
	}
	bool changed = false;
	bool hasResolvedId = false;
	for(auto it = result->resolved.cbegin(); it != result->resolved.cend(); ++it)
	{
		const QString query = it.key().trimmed();
		if(query.isEmpty())
		{
			continue;
		}
		std::optional<QString> resolvedId;
		if(it.value().has_value())
		{
			const QString trimmedId = it.value()->trimmed();
			if(!trimmedId.isEmpty())
			{
				resolvedId = trimmedId;
				hasResolvedId = true;
			}
		}
		const auto existing = self->m_resolvedSessions.constFind(query);
		if(existing == self->m_resolvedSessions.constEnd() || *existing != resolvedId)
		{
			self->m_resolvedSessions.insert(query, resolvedId);
			changed = true;
		}
	}
	for(const QString& query : batch)
	{
		if(!self->m_resolvedSessions.contains(query))
		{
			self->m_resolvedSessions.insert(query, std::nullopt);
			changed = true;
		}
	}
	if(hasResolvedId || changed)
	{
		self->rebuildKnownSessions();
	}
}

bool Workspace::invalidateResolvedSessions()
{
	const bool hadEntries = !m_resolvedSessions.isEmpty()
	                        || !m_resolvingSessions.isEmpty()
	                        || !m_pendingResolveQueries.isEmpty();
	++m_resolveGeneration;
	m_resolvedSessions.clear();
	m_resolvingSessions.clear();
	m_pendingResolveQueries.clear();
	m_resolveBatchTimer.stop();
	return hadEntries;
}

QString Workspace::effectiveCwd() const
{
	const QString id = targetId({});
	if(!id.isEmpty())
	{
		if(const auto* sessionInfo = m_directory.find(id); sessionInfo != nullptr && !sessionInfo->cwd.isEmpty())
		{
			return sessionInfo->cwd;
		}
		if(const auto* chatSession = m_chats.value(id, nullptr); chatSession != nullptr && !chatSession->cwd().isEmpty())
		{
			return chatSession->cwd();
		}
	}
	return m_cwd;
}

QStringList Workspace::visibleSessionIds() const
{
	if(m_split)
	{
		QStringList ids;
		for(const ChatSession* tile : m_tiles.tiles())
		{
			if(m_zoomed.isEmpty() || tile->sessionId() == m_zoomed)
			{
				ids.append(tile->sessionId());
			}
		}
		return ids;
	}
	return m_current == nullptr ? QStringList() : QStringList{m_current->sessionId()};
}

void Workspace::setWindowActive(bool active)
{
	if(active == m_windowActive)
	{
		return;
	}
	m_windowActive = active;
	emit windowActiveChanged();
}

bool Workspace::isProtocolOutdated() const
{
	return m_connection.isProtocolOutdated();
}

bool Workspace::isBackendLocal() const
{
	return m_connection.isLocal();
}

// Restarting stops every session of the backend, so it waits until none is working.
bool Workspace::canRestartBackend() const
{
	if(m_readOnly || !isProtocolOutdated())
	{
		return false;
	}
	const auto& live = m_directory.liveSessions();
	return std::ranges::none_of(live, [](const refgui::proto::SessionInfo& info) { return info.status.state != refgui::proto::SessionStatus::State::Idle; });
}

QString Workspace::backendUrl() const
{
	return m_connection.backendUrl();
}

QString Workspace::maskedBackendToken() const
{
	return maskSecretToken(m_connection.backendToken());
}

QString Workspace::backendSource() const
{
	if(m_temporaryBackend)
	{
		return u"temporary"_s;
	}
	if(m_cliRemoteSource)
	{
		return u"direct"_s;
	}
	if(m_cliMockSource)
	{
		return u"mock"_s;
	}
	if(!m_settings.backendUrl().isEmpty())
	{
		return u"saved"_s;
	}
	return u"auto"_s;
}

QString Workspace::editableBackendUrl() const
{
	if(m_temporaryBackend)
	{
		return m_temporaryBackend->url.toString();
	}
	if(!m_settings.backendUrl().isEmpty())
	{
		return m_settings.backendUrl();
	}
	if(m_cliRemoteSource)
	{
		return m_connection.backendUrl();
	}
	return {};
}

QString Workspace::currentEditableToken() const
{
	if(m_temporaryBackend)
	{
		return m_temporaryBackend->token;
	}
	if(!m_settings.backendUrl().isEmpty())
	{
		return m_settings.backendToken();
	}
	if(m_cliRemoteSource)
	{
		return m_connection.backendToken();
	}
	return {};
}

bool Workspace::hasEditableBackendToken() const
{
	return !currentEditableToken().isEmpty();
}

QString Workspace::maskedEditableBackendToken() const
{
	return maskSecretToken(currentEditableToken());
}

void Workspace::setFloatingMode(bool floating)
{
	if(m_readOnly && floating)
	{
		return;
	}
	if(floating == m_floatingMode)
	{
		return;
	}
	m_floatingMode = floating;
	emit floatingModeChanged();
}

void Workspace::activateFromNotification(const QString& sessionId)
{
	if(!m_readOnly)
	{
		setFloatingMode(false);
	}
	openSession(sessionId);
}

bool Workspace::anySessionWorking() const
{
	for(const refgui::proto::SessionInfo& info : m_directory.liveSessions())
	{
		if(info.status.state != refgui::proto::SessionStatus::State::Idle)
		{
			return true;
		}
	}
	for(const ChatSession* chatSession : m_chats)
	{
		if(chatSession != nullptr && chatSession->isBusy())
		{
			return true;
		}
	}
	return false;
}

QString Workspace::connectionState() const
{
	switch(m_connection.state())
	{
	case refgui::workspace::Connection::State::Connecting:
		return u"connecting"_s;
	case refgui::workspace::Connection::State::StartingBackend:
		return u"starting"_s;
	case refgui::workspace::Connection::State::Connected:
		return u"connected"_s;
	case refgui::workspace::Connection::State::Disconnected:
		return u"disconnected"_s;
	}
	Q_UNREACHABLE_RETURN(QString());
}

QString Workspace::connectionText() const
{
	switch(m_connection.state())
	{
	case refgui::workspace::Connection::State::Connecting:
		return tr("Connecting to the ref backend…");
	case refgui::workspace::Connection::State::StartingBackend:
		return tr("Starting the ref backend…");
	case refgui::workspace::Connection::State::Disconnected:
		return tr("Disconnected: %1. Trying again…").arg(m_connection.reason());
	case refgui::workspace::Connection::State::Connected:
		return {};
	}
	Q_UNREACHABLE_RETURN(QString());
}

void Workspace::retranslate()
{
	m_commands.retranslate();
	emit connectionChanged();
}

void Workspace::setReadOnly(bool readOnly)
{
	if(m_readOnly == readOnly)
	{
		return;
	}
	m_readOnly = readOnly;
	emit readOnlyChanged();
}

void Workspace::onBackendConnected()
{
	emit clearImageCacheRequested();
	const bool readOnly = m_connection.isReadOnly();
	if(readOnly)
	{
		m_configEditor.reset();
	}
	setReadOnly(readOnly);
	m_resolveUnsupported = false;
	const bool hadResolved = invalidateResolvedSessions();
	rebuildKnownSessions(hadResolved || m_directory.historyLoaded());
	emit backendChanged();
	if(readOnly)
	{
		const bool wasStarted = m_started;
		m_started = true;
		m_pendingUpdateViewRestore.reset();
		resetUpdateState();
		setFloatingMode(false);
		if(!m_dialog.isEmpty() && !isDialogAllowedInReadOnly(m_dialog))
		{
			closeDialog();
		}
		if(m_current != nullptr)
		{
			++m_showSerial;
			ChatSession* old = m_current;
			setCurrent(nullptr);
			if(old->isAttached() && !m_leaving.contains(old->sessionId()))
			{
				detachUnwaited(old);
			}
		}
		if(!m_split)
		{
			enterSplit();
		}
		updateCommandContext();
		if(!wasStarted)
		{
			emit opened(QString());
		}
		return;
	}
	if(!m_started)
	{
		m_started = true;
		openFirstSession();
	}
	fetchUpdateStatus();
}

void Workspace::toastFrom(const refgui::proto::ToastFrame& frame)
{
	using Level = refgui::proto::ToastFrame::Level;
	switch(frame.level)
	{
	case Level::Info:
		toast(refgui::workspace::ToastLevel::Info, frame.text);
		return;
	case Level::Warn:
		toast(refgui::workspace::ToastLevel::Warn, frame.text);
		return;
	case Level::Error:
		toast(refgui::workspace::ToastLevel::Error, frame.text);
		return;
	}
}

void Workspace::toast(const QString& level, const QString& text)
{
	emit toastRequested(level, text);
}

void Workspace::toastCommandUnavailable()
{
	toast(refgui::workspace::ToastLevel::Info, tr("That command is not available now."));
}

void Workspace::toastWarnings(const QStringList& warnings)
{
	if(warnings.isEmpty())
	{
		return;
	}
	toast(refgui::workspace::ToastLevel::Warn, refgui::workspace::toastText(warnings.join(u"; "_s)));
}

void Workspace::onConfigChanged(const QStringList& warnings)
{
	emit clearPreviewsRequested({});
	if(m_readOnly)
	{
		return;
	}
	if(m_config.isReloading())
	{
		// ReloadConfig's own response brings both the refreshed config and warnings.
		return;
	}
	m_config.refresh();
	toastWarnings(warnings);
}

QCoro::Task<> Workspace::detachUnwaited(ChatSession* session)
{
	const QString id = session->sessionId();
	logDropped(co_await session->detach(), "detach"_L1, id);
}

void Workspace::logDropped(const Result<void>& result, QLatin1StringView action, const QString& sessionId)
{
	if(!result && !refgui::client::isConnectionLost(result.error()))
	{
		qCWarning(lcWorkspace).noquote() << action << "of" << sessionId << "failed:" << result.error();
	}
}

void Workspace::openDialog(const QString& id, const QVariantMap& args)
{
	if(m_readOnly && !isDialogAllowedInReadOnly(id))
	{
		return;
	}
	m_dialog = id;
	m_dialogArgs = args;
	emit dialogChanged();
}

void Workspace::closeDialog()
{
	if(m_dialog.isEmpty())
	{
		return;
	}
	m_dialog.clear();
	m_dialogArgs.clear();
	emit dialogChanged();
}

// ---- Opening, closing and switching sessions --------------------------------------------

// Opens what the command line asked for.
QCoro::Task<> Workspace::openFirstSession()
{
	if(m_pendingUpdateViewRestore.has_value())
	{
		const UpdateViewSnapshot snap = std::exchange(m_pendingUpdateViewRestore, std::nullopt).value();
		if(snap.floatingMode)
		{
			setFloatingMode(true);
		}
		if(!snap.currentSessionId.isEmpty())
		{
			const Result<void> shown = co_await show(snap.currentSessionId);
			if(!shown)
			{
				qCWarning(lcWorkspace).noquote() << "could not restore pre-update session" << snap.currentSessionId << ":" << shown.error();
			}
		}
		if(snap.splitView)
		{
			co_await enterSplit();
			if(!snap.focusedTileId.isEmpty() && m_tiles.indexOf(snap.focusedTileId) >= 0)
			{
				focusTile(snap.focusedTileId);
			}
			if(!snap.zoomedId.isEmpty() && m_tiles.indexOf(snap.zoomedId) >= 0)
			{
				co_await zoomTask(snap.zoomedId);
			}
		}
		emit opened(currentId());
		co_return;
	}
	using Kind = refgui::cli::SessionStart::Kind;
	const refgui::cli::SessionStart& start = m_options.start;

	const auto fail = [this](const QString& reason) {
		m_failure = reason;
		emit failureTextChanged();
		emit openFailed(reason);
	};

	if(start.kind == Kind::None)
	{
		if(m_options.watch)
		{
			toggleSplit();
		}
		emit opened(QString());
		co_return;
	}

	QString sessionId = start.sessionId;
	if(start.kind == Kind::Continue)
	{
		const auto newest = co_await m_directory.newestIn(m_cwd);
		if(!newest)
		{
			fail(newest.error());
			co_return;
		}
		if(newest->has_value())
		{
			sessionId = (*newest)->id;
		}
		else
		{
			toast(refgui::workspace::ToastLevel::Info, tr("No earlier session in this directory. Started a new one."));
			const auto created = co_await m_directory.create(m_cwd, start.agent, start.model, takeStartupGoal());
			if(!created)
			{
				fail(created.error());
				co_return;
			}
			setCwd(created->cwd);
			sessionId = created->id;
		}
	}

	const Result<void> shown = co_await show(sessionId, takeStartupGoalUpdate());
	if(!shown)
	{
		fail(shown.error());
		co_return;
	}
	emit opened(sessionId);
	if(m_options.watch)
	{
		toggleSplit();
	}
}

ChatSession* Workspace::findSession(const QString& sessionId) const
{
	return sessionId.isEmpty() ? nullptr : m_chats.value(sessionId, nullptr);
}

ChatSession* Workspace::session(const QString& sessionId)
{
	return findSession(sessionId); // never creates one: a closed session must not come back
}

ChatSession& Workspace::chat(const QString& sessionId)
{
	ChatSession*& slot = m_chats[sessionId];
	if(slot == nullptr)
	{
		slot = new ChatSession(m_connection.backend(), m_config, sessionId, this, &m_directory);
		slot->setMessageWindowSize(m_settings.messageWindowSize());
		connect(slot, &ChatSession::infoChanged, this, [this, sessionId, slot, cwd = QString(), agent = QString()]() mutable {
			syncConfigCwd();
			const refgui::proto::SessionInfo& info = slot->controllerInfo();
			if(!cwd.isEmpty() && (cwd != info.cwd || agent != info.agent))
			{
				emit clearPreviewsRequested(sessionId);
			}
			cwd = info.cwd;
			agent = info.agent;
			const refgui::proto::SessionInfo* existing = m_directory.find(sessionId);
			if(existing != nullptr && info.id == sessionId && !m_leaving.contains(sessionId))
			{
				if(existing->title != info.title || existing->name != info.name || existing->cwd != info.cwd || existing->goal != info.goal)
				{
					refgui::proto::SessionInfo updated = *existing;
					updated.title = info.title;
					updated.name = info.name;
					updated.cwd = info.cwd;
					updated.goal = info.goal;
					updated.attached = info.attached;
					m_directory.update(updated);
				}
				else if(existing->attached != info.attached)
				{
					m_directory.updateAttached(sessionId, info.attached);
				}
			}
		});
		connect(slot->composer(), &refgui::composer::ComposerModel::toastRequested, this, &Workspace::toast);
		connect(slot, &ChatSession::messagesEvicted, this, [this, sessionId](const QStringList& ids) {
			emit sessionMessagesEvicted(sessionId, ids);
		});
		connect(slot, &ChatSession::previewPartsEvicted, this, [this, sessionId](const QStringList& parts) {
			emit sessionPreviewPartsEvicted(sessionId, parts);
		});
		connect(slot, &ChatSession::errorReported, this, [this, sessionId](const QString& text) {
			// The current session draws its errors in the conversation; the others need a toast.
			if(sessionId == currentId() && !m_split)
			{
				return;
			}
			toast(refgui::workspace::ToastLevel::Error, refgui::workspace::toastText(u"%1: %2"_s.arg(nameOf(sessionId), refgui::workspace::oneLine(text))));
		});
	}
	return *slot;
}

QString Workspace::nameOf(const QString& sessionId) const
{
	if(const refgui::proto::SessionInfo* info = m_directory.findAny(sessionId))
	{
		return refgui::workspace::SessionListModel::displayTitleFor(*info);
	}
	return sessionId;
}

// The session a command acts on: the one asked for, else the focused tile, else the current one.
QString Workspace::targetId(const QString& sessionId) const
{
	if(!sessionId.isEmpty())
	{
		return sessionId;
	}
	if(m_split && !m_focusedTile.isEmpty())
	{
		return m_focusedTile;
	}
	return currentId();
}

// The sidebar marks the session in front: in split view the one whose tile has the focus.
void Workspace::updateHighlight()
{
	const QString id = m_split && !m_focusedTile.isEmpty() ? m_focusedTile : currentId();
	m_directory.live().setCurrentId(id);
	m_directory.history().setCurrentId(id);
	if(id != m_frontId)
	{
		m_frontId = id;
		emit frontSessionChanged();
	}
	syncConfigCwd();
}

void Workspace::setCwd(const QString& cwd)
{
	if(cwd.isEmpty() || cwd == m_cwd)
	{
		return;
	}
	m_cwd = cwd;
	emit cwdChanged();
	syncConfigCwd();
}

void Workspace::syncConfigCwd()
{
	const QString next = effectiveCwd();
	if(next == m_effectiveCwd)
	{
		return;
	}
	m_effectiveCwd = next;
	emit effectiveCwdChanged();
	m_config.setCwd(m_effectiveCwd);
	if(!m_readOnly && m_settings.sidebarHistoryCurrentDir())
	{
		applyHistoryFilter(true);
	}
}

QString Workspace::historyCreatorLabel() const
{
	return m_historyCreatorId.isEmpty() ? QString() : m_directory.sessionLabel(m_historyCreatorId);
}

void Workspace::setHistoryFilter(const QString& creatorFilter, bool currentDir, const QString& creatorId)
{
	if(m_readOnly)
	{
		return;
	}
	QString nextMode = refgui::workspace::Settings::HistoryCreatorAll;
	QString nextCreatorId;
	if(creatorFilter == u"user"_s)
	{
		nextMode = refgui::workspace::Settings::HistoryCreatorUser;
	}
	else if(creatorFilter == u"creator"_s && !creatorId.isEmpty())
	{
		nextMode = u"creator"_s;
		nextCreatorId = creatorId;
	}

	const bool changed = nextMode != m_historyCreatorFilter
	                     || nextCreatorId != m_historyCreatorId
	                     || currentDir != m_settings.sidebarHistoryCurrentDir();
	m_historyCreatorFilter = nextMode;
	m_historyCreatorId = nextCreatorId;
	m_lastHistoryCreatorLabel = historyCreatorLabel();

	{
		const QScopedValueRollback guard(m_updatingHistoryFilter, true);
		if(nextMode == refgui::workspace::Settings::HistoryCreatorAll || nextMode == refgui::workspace::Settings::HistoryCreatorUser)
		{
			m_settings.setSidebarHistoryCreatorFilter(nextMode);
		}
		m_settings.setSidebarHistoryCurrentDir(currentDir);
	}

	applyHistoryFilter(true);
	if(changed)
	{
		emit historyFilterChanged();
	}
}

void Workspace::setHistorySearch(const QString& query)
{
	if(m_readOnly)
	{
		return;
	}
	const QString trimmed = query.trimmed();
	m_directory.setHistoryQuery(trimmed);
	if(trimmed != m_historySearch)
	{
		m_historySearch = trimmed;
		emit historySearchChanged();
	}
}

void Workspace::filterHistoryByCreator(const QString& sessionId)
{
	if(m_readOnly || sessionId.isEmpty())
	{
		return;
	}
	m_settings.setSidebarHistoryExpanded(true);
	setHistoryFilter(u"creator"_s, m_settings.sidebarHistoryCurrentDir(), sessionId);
}

void Workspace::applyHistoryFilter(bool refreshNow)
{
	using CreatorFilter = refgui::workspace::SessionListModel::CreatorFilter;
	CreatorFilter filter = CreatorFilter::All;
	if(m_historyCreatorFilter == refgui::workspace::Settings::HistoryCreatorUser)
	{
		filter = CreatorFilter::UserCreated;
	}
	else if(m_historyCreatorFilter == u"creator"_s && !m_historyCreatorId.isEmpty())
	{
		filter = CreatorFilter::ByCreator;
	}
	const QString cwd = m_settings.sidebarHistoryCurrentDir() ? m_effectiveCwd : QString();
	m_directory.setHistoryFilter(cwd, filter, m_historyCreatorId, refreshNow);
}

void Workspace::updateHistoryCreatorLabel()
{
	if(m_historyCreatorId.isEmpty())
	{
		return;
	}
	const QString label = historyCreatorLabel();
	if(label != m_lastHistoryCreatorLabel)
	{
		m_lastHistoryCreatorLabel = label;
		emit historyFilterChanged();
	}
}
void Workspace::setCurrent(ChatSession* session)
{
	m_current = session;
	updateHighlight();
	if(m_split)
	{
		syncTiles();
	}
	emit currentChanged();
	emit visibleSessionIdsChanged();
	emit splitCreatorsChanged();
	updateCommandContext();
}

bool Workspace::hasJumpTarget(const QVariantMap& target)
{
	if(target.isEmpty())
	{
		return false;
	}
	if(target.contains(u"seq"_s) && !target.value(u"seq"_s).isNull())
	{
		return true;
	}
	if(!target.value(u"messageId"_s).toString().trimmed().isEmpty())
	{
		return true;
	}
	return !target.value(u"toolMatchKind"_s).toString().trimmed().isEmpty()
	       && !target.value(u"toolMatchNeedle"_s).toString().trimmed().isEmpty();
}

void Workspace::focusLiveSessionInSplit(const QString& sessionId, const QVariantMap& target)
{
	if(!m_zoomed.isEmpty() && m_zoomed != sessionId)
	{
		zoomTile(sessionId);
	}
	else
	{
		focusTile(sessionId);
	}
	if(!hasJumpTarget(target))
	{
		return;
	}
	if(ChatSession* tile = findSession(sessionId))
	{
		tile->jumpToTarget(target);
	}
}

void Workspace::openSession(const QString& sessionId, const QVariantMap& target)
{
	if(sessionId.isEmpty())
	{
		return;
	}
	if(m_readOnly)
	{
		if(!m_split || m_directory.find(sessionId) == nullptr)
		{
			return;
		}
		if(m_tiles.indexOf(sessionId) < 0)
		{
			setSplitFilter(u"all"_s);
		}
		if(m_tiles.indexOf(sessionId) >= 0)
		{
			focusLiveSessionInSplit(sessionId, target);
		}
		return;
	}
	if(m_split)
	{
		if(!m_floatingMode && m_tiles.indexOf(sessionId) >= 0)
		{
			focusLiveSessionInSplit(sessionId, target);
			return;
		}
		leaveSplit(false, sessionId, target);
		return;
	}
	if(sessionId == currentId())
	{
		++m_showSerial;
		if(hasJumpTarget(target) && m_current != nullptr)
		{
			m_current->jumpToTarget(target);
		}
		return;
	}
	[](QPointer<Workspace> self, QString id, QVariantMap jumpTarget) -> QCoro::Task<> {
		auto task = self->show(id);
		const int serial = self->m_showSerial;
		const Result<void> shown = co_await std::move(task);
		if(!self || serial != self->m_showSerial)
		{
			co_return;
		}
		if(!self->toastFailure(shown) && hasJumpTarget(jumpTarget) && self->m_current != nullptr && self->m_current->sessionId() == id)
		{
			self->m_current->jumpToTarget(jumpTarget);
		}
	}(QPointer<Workspace>(this), sessionId, target);
}

// Makes the session current: attaches it and puts it on screen.
QCoro::Task<Workspace::Done> Workspace::show(QString sessionId, std::optional<refgui::proto::GoalUpdate> goal)
{
	if(m_readOnly)
	{
		co_return refgui::client::readOnlyFailure(tr("Read-only observer mode."));
	}
	const QPointer<Workspace> self(this);
	const int serial = ++m_showSerial;
	ChatSession& target = chat(sessionId);
	const QPointer<ChatSession> targetPtr(&target);
	const auto stillCurrent = [self, serial, sessionId, targetPtr]() {
		return self && serial == self->m_showSerial && !self->m_leaving.contains(sessionId)
		       && self->m_chats.value(sessionId) == targetPtr;
	};
	auto attachOp = target.attach(true, std::move(goal), stillCurrent);
	const quint64 attachGen = target.attachGeneration();
	const Result<void> attached = co_await std::move(attachOp);
	if(!self)
	{
		co_return Result<void>();
	}
	if(!stillCurrent() || (targetPtr && targetPtr->attachGeneration() != attachGen))
	{
		// The user has moved on to another session, entered split view, detached, or disconnected meanwhile.
		// Only release an extra server-side subscription when nobody else needs this session,
		// and never call detach()/background() on an unattached controller.
		bool unzoomed = false;
		if(attached && m_connection.isConnected())
		{
			const bool stillForegroundNeeded = (m_current != nullptr && m_current->sessionId() == sessionId)
			                                   || (m_split && m_zoomed == sessionId);
			const bool activeTile = m_split && (m_tiles.indexOf(sessionId) >= 0 || backgroundTileIds().contains(sessionId))
			                        && !m_leaving.contains(sessionId);
			const bool newerAttachInFlight = targetPtr && targetPtr->isAttachingCurrent();
			if(!stillForegroundNeeded && !newerAttachInFlight)
			{
				if(activeTile)
				{
					if(!isUnzooming(sessionId))
					{
						if(targetPtr && targetPtr->isAttached())
						{
							beginUnzooming(sessionId);
							unzoomed = true;
							const Result<void> bg = co_await targetPtr->background();
							if(!self)
							{
								co_return Result<void>();
							}
							logDropped(bg, "background"_L1, sessionId);
						}
						else
						{
							beginUnzooming(sessionId);
							unzoomed = true;
							const Result<void> detached = co_await m_connection.backend().client().detach(sessionId);
							if(!self)
							{
								co_return Result<void>();
							}
							logDropped(detached, "detach"_L1, sessionId);
						}
					}
				}
				else if(!m_leaving.contains(sessionId))
				{
					const Result<void> detached = co_await m_connection.backend().client().detach(sessionId);
					if(!self)
					{
						co_return Result<void>();
					}
					logDropped(detached, "detach"_L1, sessionId);
				}
			}
		}
		if(m_split && m_tiles.indexOf(sessionId) >= 0 && !m_leaving.contains(sessionId))
		{
			syncTiles();
		}
		if(unzoomed && self)
		{
			endUnzooming(sessionId);
		}
		co_return Result<void>();
	}
	if(!attached)
	{
		co_return std::unexpected(attached.error());
	}
	ChatSession* old = m_current;
	setCurrent(&target);
	const bool shouldDetachOld = old != nullptr && old != &target && old->isAttached() && !m_leaving.contains(old->sessionId());
	if(shouldDetachOld)
	{
		const QString oldId = old->sessionId();
		const Result<void> detached = co_await old->detach();
		if(!self)
		{
			co_return Result<void>();
		}
		logDropped(detached, "detach"_L1, oldId);
	}
	co_return Result<void>();
}

void Workspace::detachCurrent()
{
	if(m_readOnly)
	{
		return;
	}
	++m_showSerial;
	if(m_split)
	{
		if(!m_zoomed.isEmpty())
		{
			unzoom();
		}
		if(ChatSession* old = m_current; old != nullptr)
		{
			const QString id = old->sessionId();
			const bool downgradeToTile = old->isAttached() && !m_leaving.contains(id);
			if(downgradeToTile)
			{
				beginUnzooming(id);
			}
			setCurrent(nullptr);
			if(downgradeToTile)
			{
				backgroundInSplit(old);
			}
		}
		return;
	}
	ChatSession* old = m_current;
	if(old == nullptr)
	{
		return;
	}
	setCurrent(nullptr);
	if(old->isAttached() && !m_leaving.contains(old->sessionId()))
	{
		detachUnwaited(old);
	}
}

QCoro::Task<> Workspace::backgroundInSplit(ChatSession* session)
{
	const QPointer<Workspace> self(this);
	const QString id = session->sessionId();
	const Result<void> bg = co_await session->background();
	if(!self)
	{
		co_return;
	}
	endUnzooming(id);
	logDropped(bg, "background"_L1, id);
}

void Workspace::newSession(const QString& cwd, const QJSValue& cb)
{
	if(rejectIfReadOnly(cb))
	{
		return;
	}
	createAndShow(cwd.isEmpty() ? m_cwd : cwd, wrap(cb));
}

QCoro::Task<> Workspace::createAndShow(QString cwd, Reply reply)
{
	const auto created = co_await m_directory.create(cwd, m_options.start.agent, m_options.start.model, takeStartupGoal());
	if(!created)
	{
		report(reply, false, created.error().message);
		co_return;
	}
	setCwd(created->cwd);
	const Result<void> shown = co_await show(created->id);
	if(!shown)
	{
		report(reply, false, shown.error().message);
		co_return;
	}
	report(reply, true, created->id);
}

void Workspace::requestCloseSession(const QString& sessionId)
{
	if(m_readOnly || sessionId.isEmpty())
	{
		return;
	}
	const refgui::proto::SessionInfo* info = m_directory.find(sessionId);
	const bool working = info != nullptr && info->status.state != refgui::proto::SessionStatus::State::Idle;
	if(working)
	{
		openDialog(u"close"_s, {{u"sessionId"_s, sessionId}});
		return;
	}
	closeSession(sessionId);
}

void Workspace::closeSession(const QString& sessionId)
{
	if(m_readOnly || sessionId.isEmpty())
	{
		return;
	}
	closeTask(sessionId);
}

QCoro::Task<> Workspace::closeTask(QString sessionId)
{
	const Result<void> closed = co_await whenLive(sessionId, [this, sessionId] { return m_directory.close(sessionId); });
	if(toastFailure(closed))
	{
		co_return;
	}
	handleGone(sessionId);
}

void Workspace::moveRunningSession(const QString& sessionId, int toIndex)
{
	if(m_readOnly)
	{
		return;
	}
	const auto& live = m_directory.live();
	const int count = live.count();
	if(sessionId.isEmpty() || count <= 1)
	{
		return;
	}
	QStringList order;
	order.reserve(count);
	int fromIndex = -1;
	for(int row = 0; row < count; ++row)
	{
		const QString id = live.data(live.index(row), refgui::workspace::SessionListModel::SessionIdRole).toString();
		if(id == sessionId)
		{
			fromIndex = row;
		}
		order.append(id);
	}
	if(fromIndex < 0)
	{
		return;
	}
	const int pinnedCount = live.pinnedCount();
	const bool movingPinned = live.isPinnedAt(fromIndex);
	const int minIndex = movingPinned ? 0 : pinnedCount;
	const int maxIndex = movingPinned ? std::max(0, pinnedCount - 1) : count - 1;
	const int clamped = std::clamp(toIndex, minIndex, maxIndex);
	if(clamped == fromIndex)
	{
		return;
	}
	order.move(fromIndex, clamped);
	preservePendingRestoreOrder(order);
	m_settings.setSidebarRunningOrder(order);
}

void Workspace::restoreStashedSessionAt(const QString& groupId, const QString& sessionId, int targetIndex, bool pinned)
{
	if(m_readOnly || groupId.isEmpty() || sessionId.isEmpty())
	{
		return;
	}
	if(targetIndex < 0)
	{
		m_stash.restoreGroupMember(groupId, sessionId);
		return;
	}
	const auto& live = m_directory.live();
	const int count = live.count();
	QStringList order;
	order.reserve(count + 1);
	int existingIndex = -1;
	for(int row = 0; row < count; ++row)
	{
		const QString id = live.data(live.index(row), refgui::workspace::SessionListModel::SessionIdRole).toString();
		if(id == sessionId)
		{
			existingIndex = row;
		}
		order.append(id);
	}
	if(existingIndex >= 0)
	{
		const int toIndex = existingIndex < targetIndex ? targetIndex - 1 : targetIndex;
		moveRunningSession(sessionId, toIndex);
		m_stash.restoreGroupMember(groupId, sessionId);
		return;
	}
	const int pinnedCount = live.pinnedCount();
	const int minIndex = pinned ? 0 : pinnedCount;
	const int maxIndex = pinned ? pinnedCount : count;
	const int clamped = std::clamp(targetIndex, minIndex, maxIndex);
	order.removeAll(sessionId);
	order.insert(clamped, sessionId);
	m_pendingRestoreOrderIds.insert(sessionId);
	preservePendingRestoreOrder(order);
	m_settings.setSidebarRunningOrder(order);
	m_stash.restoreGroupMember(groupId, sessionId);
}

void Workspace::preservePendingRestoreOrder(QStringList& order) const
{
	if(m_pendingRestoreOrderIds.isEmpty())
	{
		return;
	}
	const QStringList previous = m_settings.sidebarRunningOrder();
	for(qsizetype i = 0; i < previous.size(); ++i)
	{
		const QString& id = previous.at(i);
		if(!m_pendingRestoreOrderIds.contains(id) || order.contains(id))
		{
			continue;
		}
		int insertAt = 0;
		for(qsizetype prevIdx = i - 1; prevIdx >= 0; --prevIdx)
		{
			const int anchorIndex = static_cast<int>(order.indexOf(previous.at(prevIdx)));
			if(anchorIndex >= 0)
			{
				insertAt = anchorIndex + 1;
				break;
			}
		}
		order.insert(insertAt, id);
	}
}

// A session ended, closed here or elsewhere: forgets it, and when it was the current one in single view
// switches to another live session or leaves the workspace empty.
void Workspace::handleGone(const QString& sessionId)
{
	if(!m_chats.contains(sessionId) || m_leaving.contains(sessionId))
	{
		return;
	}
	m_leaving.insert(sessionId);
	if(sessionId != currentId())
	{
		dropChat(sessionId);
		return;
	}
	leaveCurrent(sessionId);
}

QCoro::Task<> Workspace::leaveCurrent(QString closedId)
{
	if(m_split)
	{
		setCurrent(nullptr);
		dropChat(closedId);
		co_return;
	}
	QString next;
	for(const refgui::proto::SessionInfo& info : m_directory.liveSessions())
	{
		if(info.id != closedId && !m_leaving.contains(info.id))
		{
			next = info.id;
			break;
		}
	}
	if(!next.isEmpty())
	{
		const Result<void> shown = co_await show(next);
		toastFailure(shown);
	}
	if(currentId() == closedId)
	{
		setCurrent(nullptr);
	}
	dropChat(closedId);
}

void Workspace::dropChat(const QString& sessionId)
{
	// While the backend still lists the session, nothing may bring it back (see syncTiles).
	if(!m_seenLive.contains(sessionId))
	{
		m_leaving.remove(sessionId);
	}
	ChatSession* gone = m_chats.take(sessionId);
	if(gone == nullptr)
	{
		return;
	}
	if(m_split)
	{
		syncTiles();
	}
	emit sessionDropped(gone);
	m_stage.deleteWhenLeft(gone); // its tile may still be fading out
}

// Reacts to the backend's session list: sessions that disappeared were closed.
void Workspace::onLiveChanged()
{
	QHash<QString, QString> now;
	QSet<QString> nowPinned;
	struct NewlyPinned
	{
		QString id;
		qint64 pinnedAt = 0;
	};
	QList<NewlyPinned> newlyPinned;
	for(const refgui::proto::SessionInfo& info : m_directory.liveSessions())
	{
		now.insert(info.id, info.cwd);
		if(info.isPinned())
		{
			nowPinned.insert(info.id);
			if(m_seenLive.contains(info.id) && !m_pinnedLive.contains(info.id))
			{
				newlyPinned.append({info.id, info.pinnedAt.value_or(0)});
			}
		}
	}
	const QHash<QString, QString> before = std::exchange(m_seenLive, now);
	m_pinnedLive = std::move(nowPinned);
	syncKnownSessionsFromDirectory();
	for(auto it = before.cbegin(); it != before.cend(); ++it)
	{
		if(now.contains(it.key()))
		{
			continue;
		}
		// A session the backend offers to restore may come back with that; it stays open until the
		// offer was answered (onRestoreOfferChanged).
		if(m_connection.backend().isRestoreOffered(it.key()))
		{
			m_restoreDeferred.insert(it.key());
			continue;
		}
		handleGone(it.key());
	}
	// Sessions that wait for the restore offer (onRestoreOfferChanged): one the backend lists now came
	// back and attaches again; one it neither lists nor offers was not restored: gone.
	const QSet<QString> waiting = m_restoreDeferred;
	for(const QString& id : waiting)
	{
		if(now.contains(id))
		{
			m_restoreDeferred.remove(id);
			if(ChatSession* session = findSession(id))
			{
				session->resumeDeferredReattach();
			}
		}
		else if(!m_connection.backend().isRestoreOffered(id))
		{
			m_restoreDeferred.remove(id);
			handleGone(id);
		}
	}
	// Closed sessions the backend no longer lists cannot come back.
	m_leaving.removeIf([this, &now](const QString& id) { return !now.contains(id) && !m_chats.contains(id); });
	m_pendingRestoreOrderIds.removeIf([&now](const QString& id) { return now.contains(id); });
	if(!m_readOnly)
	{
		const QStringList currentOrder = m_settings.sidebarRunningOrder();
		if(!currentOrder.isEmpty())
		{
			QStringList pruned;
			pruned.reserve(currentOrder.size());
			for(const QString& id : currentOrder)
			{
				if(now.contains(id) || m_pendingRestoreOrderIds.contains(id))
				{
					pruned.append(id);
				}
			}
			if(!newlyPinned.isEmpty())
			{
				std::ranges::sort(newlyPinned, [](const NewlyPinned& a, const NewlyPinned& b) {
					return a.pinnedAt < b.pinnedAt;
				});
				for(const NewlyPinned& pinnedInfo : newlyPinned)
				{
					pruned.removeAll(pinnedInfo.id);
					pruned.prepend(pinnedInfo.id);
				}
			}
			if(pruned != currentOrder)
			{
				m_settings.setSidebarRunningOrder(pruned);
			}
		}
	}
	if(m_split)
	{
		syncTiles();
	}
	updateCommandContext();
	syncConfigCwd();
	emit splitCreatorsChanged();
	emit backendChanged(); // canRestartBackend depends on the sessions' states
}

QVariantList Workspace::restoreOffer()
{
	const std::optional<refgui::proto::RestoreOffer>& offer = m_connection.backend().restoreOffer();
	if(!offer)
	{
		return {};
	}
	QVariantList rows;
	rows.reserve(offer->sessions.size());
	for(const refgui::proto::RestoreCandidate& candidate : offer->sessions)
	{
		rows.append(QVariantMap{{u"name"_s, refgui::workspace::SessionListModel::displayTitleFor(candidate.info)},
		                        {u"interrupted"_s, candidate.interrupted}});
	}
	return rows;
}

void Workspace::answerRestore(bool accept)
{
	if(m_restoreBusy)
	{
		return;
	}
	m_restoreBusy = true;
	emit restoreBusyChanged();
	[](QPointer<Workspace> self, bool accepted) -> QCoro::Task<> {
		const Result<refgui::proto::RestoreAnswer> answer = co_await self->m_connection.backend().client().answerRestore(accepted);
		if(!self)
		{
			co_return;
		}
		self->m_restoreBusy = false;
		emit self->restoreBusyChanged();
		if(!answer)
		{
			// Another front end answered first: its frame already did what was needed.
			if(answer.error().code != NoRestoreOfferCode)
			{
				self->toastFailure(answer);
			}
			co_return;
		}
		if(answer->failed.isEmpty())
		{
			co_return;
		}
		QStringList reasons;
		for(const refgui::proto::RestoreFailure& failure : answer->failed)
		{
			reasons.append(u"%1: %2"_s.arg(failure.name, failure.error));
		}
		const int failedCount = static_cast<int>(answer->failed.size());
		const QString text = tr("%n session(s) could not be restored: %1", nullptr, failedCount).arg(reasons.join(u"; "_s));
		self->toast(refgui::workspace::ToastLevel::Error, refgui::workspace::toastText(text));
	}(QPointer<Workspace>(this), accept);
}

// The backend announced, answered or dropped the restore offer. The sessions the answer brought
// back attach again; the others are gone after all, unless the session was attached meanwhile (a
// request of its view, see whenLive, or opening it: that brings it back too, and drops the
// offer). Without a current session, the one some front end had in front is opened (not in split
// view, where the tiles follow the live list).
void Workspace::onRestoreOfferChanged(const QStringList& restoredIds, const QString& previousViewed)
{
	emit restoreOfferChanged();
	const refgui::client::Backend& backend = m_connection.backend();
	if(backend.restoreOffer())
	{
		return; // Hello announced it: the deferred sessions keep waiting
	}
	// The views that wait with their reattach (SessionController::isReattachDeferred) stay open
	// only until the offer decides, like the sessions that left the live list while it was pending.
	for(ChatSession* session : std::as_const(m_chats))
	{
		if(session->isReattachDeferred())
		{
			m_restoreDeferred.insert(session->sessionId());
		}
	}
	if(backend.state() != refgui::client::Backend::State::Connected)
	{
		// Hello without the offer, before connected(): another front end may have answered it while
		// we were disconnected. Which sessions came back tells the live list (onLiveChanged).
		return;
	}
	const QSet<QString> deferred = std::exchange(m_restoreDeferred, QSet<QString>{});
	for(const QString& id : deferred)
	{
		ChatSession* session = findSession(id);
		if(restoredIds.contains(id))
		{
			if(session != nullptr)
			{
				session->resumeDeferredReattach();
			}
			continue;
		}
		// Attached meanwhile, or being attached: the backend made it live and the list says so a
		// moment later.
		const bool attaching = session != nullptr && !session->isReattachDeferred() && (session->isAttached() || session->isAttaching());
		if(!attaching)
		{
			handleGone(id);
		}
	}
	const bool nothingToOpen = m_split || m_current != nullptr || previousViewed.isEmpty() || !restoredIds.contains(previousViewed);
	if(nothingToOpen)
	{
		return;
	}
	[](QPointer<Workspace> self, QString id) -> QCoro::Task<> {
		const Result<void> shown = co_await self->show(id);
		if(self)
		{
			self->toastFailure(shown);
		}
	}(QPointer<Workspace>(this), previousViewed);
}
