#include "workspace/session_directory.h"

#include <QLoggingCategory>
#include <QPointer>
#include <QScopedValueRollback>

#include <algorithm>
#include <chrono>
#include <utility>

using namespace std::chrono_literals;
using namespace Qt::StringLiterals;

namespace refgui::workspace
{

namespace
{

Q_LOGGING_CATEGORY(lcDirectory, "refgui.workspace.directory")

// Session changes come in bursts (a turn ends, the title changes); fetch the history once.
constexpr auto HistoryDelay = 1000ms;
constexpr auto HistorySearchDelay = 150ms;
constexpr auto CloseHistoryFallbackDelay = 150ms;

bool historySessionBefore(const proto::SessionInfo& a, const proto::SessionInfo& b)
{
	if(a.isPinned() != b.isPinned())
	{
		return a.isPinned();
	}
	if(a.isPinned() && b.isPinned() && a.pinnedAt != b.pinnedAt)
	{
		return a.pinnedAt.value_or(0) > b.pinnedAt.value_or(0);
	}
	const qint64 timeA = a.closedAt.value_or(0) > 0 ? *a.closedAt : a.updatedAt;
	const qint64 timeB = b.closedAt.value_or(0) > 0 ? *b.closedAt : b.updatedAt;
	if(timeA != timeB)
	{
		return timeA > timeB;
	}
	return a.id > b.id;
}

QString creatorWireValue(SessionListModel::CreatorFilter filter, const QString& creatorId)
{
	switch(filter)
	{
	case SessionListModel::CreatorFilter::All:
		return {};
	case SessionListModel::CreatorFilter::UserCreated:
		return QStringLiteral("user");
	case SessionListModel::CreatorFilter::ByCreator:
		return creatorId;
	}
	return {};
}

auto readOnlyError()
{
	return client::readOnlyFailure(SessionDirectory::tr("Read-only observer mode."));
}

} // namespace

SessionDirectory::SessionDirectory(Connection& connection, QObject* parent)
	: QObject(parent)
	, m_connection(connection)
	, m_backend(connection.backend())
{
	m_historyTimer.setSingleShot(true);
	m_historyTimer.setInterval(HistoryDelay);
	connect(&m_historyTimer, &QTimer::timeout, this, [this] {
		loadHistory();
		loadUnfilteredHistory();
	});
	m_historySearchTimer.setSingleShot(true);
	m_historySearchTimer.setInterval(HistorySearchDelay);
	connect(&m_historySearchTimer, &QTimer::timeout, this, &SessionDirectory::loadHistory);
	m_closeFallbackTimer.setSingleShot(true);
	m_closeFallbackTimer.setInterval(CloseHistoryFallbackDelay);
	connect(&m_closeFallbackTimer, &QTimer::timeout, this, [this] {
		m_awaitingCloseHistoryIds.clear();
		if(m_historyAtTop)
		{
			refreshHistory(true);
		}
		else
		{
			m_historyStaleTop = true;
			loadUnfilteredHistory();
		}
	});
	// Through the Connection, like the window's other handlers, so they run in the order they were connected.
	connect(&connection, &Connection::connected, this, [this] {
		loadLive();
		m_closeFallbackTimer.stop();
		m_pendingClosedHistoryIds.clear();
		m_awaitingCloseHistoryIds.clear();
		if(m_connection.isReadOnly())
		{
			m_historyTimer.stop();
			m_historySearchTimer.stop();
			++m_historyRequest;
			++m_historyEpoch;
			m_historyLoading = false;
			++m_unfilteredHistoryRequest;
			m_loadedHistoryPages.clear();
			m_loadingHistoryPages.clear();
			m_historyStaleTop = false;
			const bool hadPersisted = !m_persisted.isEmpty() || m_history.count() > 0 || m_historyLoaded;
			m_persisted.clear();
			m_history.resetPaged(0, HistoryPageSize);
			if(m_historyLoaded)
			{
				m_historyLoaded = false;
				emit historyLoadedChanged();
			}
			if(hadPersisted)
			{
				applyHistory(false);
			}
		}
		else
		{
			loadHistory();
			loadUnfilteredHistory();
		}
		if(m_watchAll)
		{
			resubscribe();
		}
	});
	connect(&m_backend.client(), &client::ServerClient::frameReceived, this, &SessionDirectory::onFrame);
	connect(&m_history, &SessionListModel::pageNeeded, this, &SessionDirectory::loadHistoryPage);
	connect(&m_history, &SessionListModel::pageInvalidated, this, [this](int page) {
		m_loadedHistoryPages.remove(page);
		m_loadingHistoryPages.remove(page);
		if(!m_inHistoryRefresh)
		{
			rebuildKnownSessions();
		}
	});
}

bool SessionDirectory::hasSidebarFilter() const
{
	return !m_historyCwd.isEmpty() || !m_historyCreator.isEmpty() || !m_historyQuery.isEmpty();
}

void SessionDirectory::setHistoryFilter(const QString& cwd, SessionListModel::CreatorFilter creatorFilter, const QString& creatorId, bool refreshNow)
{
	const QString creator = creatorWireValue(creatorFilter, creatorId);
	m_history.setFilters(cwd, creatorFilter, creatorId);
	if(cwd == m_historyCwd && creator == m_historyCreator)
	{
		return;
	}
	m_historyCwd = cwd;
	m_historyCreator = creator;
	++m_historyRequest;
	++m_historyEpoch;
	m_historyLoading = false;
	m_loadedHistoryPages.clear();
	m_loadingHistoryPages.clear();
	m_historyStaleTop = false;
	if(refreshNow && !m_connection.isReadOnly())
	{
		m_historySearchTimer.stop();
		loadHistory();
	}
}

void SessionDirectory::setHistoryQuery(const QString& query)
{
	const QString trimmed = query.trimmed();
	m_history.setFilter(trimmed);
	if(trimmed == m_historyQuery)
	{
		return;
	}
	m_historyQuery = trimmed;
	++m_historyRequest;
	++m_historyEpoch;
	m_historyLoading = false;
	m_loadedHistoryPages.clear();
	m_loadingHistoryPages.clear();
	m_historyStaleTop = false;
	if(!m_connection.isReadOnly())
	{
		m_historySearchTimer.start();
	}
}

void SessionDirectory::setHistoryAtTop(bool atTop)
{
	if(atTop == m_historyAtTop)
	{
		return;
	}
	m_historyAtTop = atTop;
	if(m_historyAtTop && m_historyStaleTop)
	{
		m_historyStaleTop = false;
		refreshHistoryPage0();
	}
}

void SessionDirectory::refreshHistoryPage0()
{
	m_historyTimer.stop();
	m_historySearchTimer.stop();
	loadHistory();
}

void SessionDirectory::markHistoryTopStale()
{
	if(m_historyAtTop)
	{
		m_historyStaleTop = false;
		refreshHistoryPage0();
	}
	else
	{
		m_historyStaleTop = true;
	}
}

void SessionDirectory::refreshHistory(bool immediate)
{
	if(m_connection.isReadOnly())
	{
		return;
	}
	if(immediate)
	{
		m_historyTimer.stop();
		m_historySearchTimer.stop();
		loadHistory();
		loadUnfilteredHistory();
		return;
	}
	if(!m_historyTimer.isActive())
	{
		m_historyTimer.start();
	}
}

QList<proto::SessionInfo> SessionDirectory::allSessions() const
{
	QList<proto::SessionInfo> all = m_liveSessions;
	for(proto::SessionInfo info : m_persisted)
	{
		if(!m_live.contains(info.id))
		{
			info.live = false;
			all.append(std::move(info));
		}
	}
	return all;
}


const proto::SessionInfo* SessionDirectory::findAny(const QString& sessionId) const
{
	if(const proto::SessionInfo* liveInfo = m_live.find(sessionId))
	{
		return liveInfo;
	}
	const auto it = m_knownSessions.constFind(sessionId);
	return it == m_knownSessions.constEnd() ? nullptr : &*it;
}

void SessionDirectory::update(const proto::SessionInfo& info)
{
	QList<proto::SessionInfo> sessions = m_liveSessions;
	const auto same = [&info](const proto::SessionInfo& other) { return other.id == info.id; };
	const auto it = std::ranges::find_if(sessions, same);
	if(it == sessions.end())
	{
		sessions.append(info);
	}
	else
	{
		*it = info;
	}
	setLive(std::move(sessions));
	emit sessionUpdated(info);
}

void SessionDirectory::updateAttached(const QString& sessionId, quint32 attached)
{
	if(sessionId.isEmpty())
	{
		return;
	}
	for(qsizetype i = 0; i < m_liveSessions.size(); ++i)
	{
		if(m_liveSessions.at(i).id == sessionId)
		{
			if(m_liveSessions.at(i).attached == attached)
			{
				return;
			}
			QList<proto::SessionInfo> sessions = m_liveSessions;
			sessions[i].attached = attached;
			setLive(std::move(sessions));
			return;
		}
	}
}

void SessionDirectory::setLiveOrder(const QStringList& ids)
{
	m_live.setLiveOrder(ids);
	m_choices.setLiveOrder(ids);
}

void SessionDirectory::forgetPersisted(const QString& sessionId)
{
	m_persisted.removeIf([&sessionId](const proto::SessionInfo& info) { return info.id == sessionId; });
	{
		const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
		m_history.removePagedSession(sessionId);
	}
	applyHistory();
	emit historyInvalidated();
}

void SessionDirectory::reset()
{
	m_historyTimer.stop();
	m_historySearchTimer.stop();
	m_closeFallbackTimer.stop();
	m_pendingClosedHistoryIds.clear();
	m_awaitingCloseHistoryIds.clear();
	m_historyStaleTop = false;
	++m_historyRequest;
	++m_historyEpoch;
	m_historyLoading = false;
	++m_unfilteredHistoryRequest;
	m_loadedHistoryPages.clear();
	m_loadingHistoryPages.clear();
	m_liveSessions.clear();
	m_persisted.clear();
	m_knownSessions.clear();
	m_watchAll = false;
	m_live.setSessions({});
	m_history.resetPaged(0, HistoryPageSize);
	m_choices.setSessions({});
	m_live.setKnownSessions({});
	m_history.setKnownSessions({});
	m_choices.setKnownSessions({});
	if(m_historyLoaded)
	{
		m_historyLoaded = false;
		emit historyLoadedChanged();
	}
	emit liveChanged();
	emit historyUpdated();
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::adopt(QCoro::Task<Result<proto::SessionInfo>> request)
{
	const QPointer<SessionDirectory> self(this); // the directory can be gone when the answer arrives
	const Result<proto::SessionInfo> info = co_await std::move(request);
	if(!info)
	{
		co_return std::unexpected(info.error());
	}
	if(self)
	{
		update(*info);
	}
	co_return Result<void>();
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::rename(QString sessionId, QString name)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await adopt(m_backend.client().rename(std::move(sessionId), std::move(name)));
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::setTitle(QString sessionId, QString title)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await adopt(m_backend.client().setTitle(std::move(sessionId), std::move(title)));
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::setGoal(QString sessionId, std::optional<proto::SessionGoal> goal)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await adopt(m_backend.client().setGoal(std::move(sessionId), std::move(goal)));
}

QCoro::Task<SessionDirectory::Result<proto::SessionInfo>> SessionDirectory::setPinned(QString sessionId, bool pinned)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	const QPointer<SessionDirectory> self(this);
	const Result<proto::SessionInfo> updated = co_await m_backend.client().setPinned(std::move(sessionId), pinned);
	if(!updated)
	{
		co_return std::unexpected(updated.error());
	}
	if(self)
	{
		if(updated->live || m_live.contains(updated->id))
		{
			update(*updated);
		}
		else
		{
			updatePersisted(*updated);
		}
	}
	co_return updated;
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::setCwd(QString sessionId, QString path)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await adopt(m_backend.client().setCwd(std::move(sessionId), std::move(path)));
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::setModel(QString sessionId, proto::ModelRef model)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await adopt(m_backend.client().setModel(std::move(sessionId), std::move(model)));
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::setAgent(QString sessionId, QString agent)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await adopt(m_backend.client().setAgent(std::move(sessionId), std::move(agent)));
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::setVariant(QString sessionId, std::optional<QString> variant)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await adopt(m_backend.client().setVariant(std::move(sessionId), std::move(variant)));
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::compact(QString sessionId)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().compact(std::move(sessionId));
}

QCoro::Task<SessionDirectory::Result<QString>> SessionDirectory::exportTranscript(QString sessionId, QString path)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().exportTranscript(std::move(sessionId), std::move(path));
}

QCoro::Task<SessionDirectory::Result<QString>> SessionDirectory::peerCommand(QString sessionId, QString command, QString args)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().peerCommand(std::move(sessionId), std::move(command), std::move(args));
}

QCoro::Task<SessionDirectory::Result<proto::GoalFileContent>> SessionDirectory::goalFile(QString sessionId, QString messageId, QString callId, QString path)
{
	co_return co_await m_backend.client().getGoalFile(std::move(sessionId), std::move(messageId), std::move(callId), std::move(path));
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::close(QString sessionId)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().closeSession(std::move(sessionId));
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::remove(QString sessionId)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	const QPointer<SessionDirectory> self(this);
	const Result<void> deleted = co_await m_backend.client().deleteSession(std::move(sessionId));
	if(self && deleted)
	{
		emit historyInvalidated();
	}
	co_return deleted;
}

QCoro::Task<SessionDirectory::Result<proto::SessionInfo>> SessionDirectory::create(QString cwd,
                                                                                   std::optional<QString> agent,
                                                                                   std::optional<proto::ModelRef> model,
                                                                                   std::optional<proto::SessionGoal> goal)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	const QPointer<SessionDirectory> self(this); // the directory can be gone when the answer arrives
	const Result<proto::SessionInfo> created = co_await m_backend.client().createSession(std::move(cwd), std::move(agent), std::move(model), std::move(goal));
	if(created && self)
	{
		update(*created);
	}
	co_return created;
}

QCoro::Task<SessionDirectory::Result<std::optional<proto::SessionInfo>>> SessionDirectory::newestIn(QString cwd)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	constexpr int NewestOnly = 1;
	const auto history = co_await m_backend.client().listHistory(std::move(cwd), NewestOnly);
	if(!history)
	{
		co_return std::unexpected(history.error());
	}
	co_return history->isEmpty() ? std::nullopt : std::optional<proto::SessionInfo>(history->first());
}

QCoro::Task<SessionDirectory::Result<proto::DirListing>> SessionDirectory::listDirs(QString path, std::optional<QString> cwd, bool includeFiles)
{
	if(m_connection.isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().listDirs(std::move(path), std::move(cwd), includeFiles);
}

QCoro::Task<SessionDirectory::Result<void>> SessionDirectory::setWatchAll(bool enabled)
{
	const QPointer<SessionDirectory> self(this);
	m_watchAll = enabled;
	const auto watching = co_await m_backend.client().watchAll(enabled);
	if(!self)
	{
		co_return Result<void>();
	}
	if(!watching)
	{
		co_return std::unexpected(watching.error());
	}
	if(enabled && m_watchAll)
	{
		setLive(*watching);
	}
	co_return Result<void>();
}

QCoro::Task<> SessionDirectory::resubscribe()
{
	const QPointer<SessionDirectory> self(this);
	const auto watching = co_await m_backend.client().watchAll(true);
	if(!self)
	{
		co_return;
	}
	if(!watching)
	{
		if(!client::isConnectionLost(watching.error()))
		{
			qCWarning(lcDirectory).noquote() << "watching all sessions again failed:" << watching.error();
		}
		co_return;
	}
	if(m_watchAll)
	{
		setLive(*watching);
	}
}

QCoro::Task<> SessionDirectory::loadLive()
{
	const QPointer<SessionDirectory> self(this);
	const auto sessions = co_await m_backend.client().listSessions();
	if(!self)
	{
		co_return;
	}
	if(!sessions)
	{
		emit failed(sessions.error());
		co_return;
	}
	setLive(*sessions);
}

QCoro::Task<> SessionDirectory::loadHistory()
{
	if(m_backend.state() != client::Backend::State::Connected || m_connection.isReadOnly())
	{
		co_return;
	}
	const QPointer<SessionDirectory> self(this);
	const int request = ++m_historyRequest;
	const int epoch = m_historyEpoch;
	m_historyLoading = true;
	const auto page = co_await m_backend.client().listHistoryPage(
		m_historyCwd, HistoryPageSize, 0, m_historyCreator, m_historyQuery, true);
	if(!self || request != m_historyRequest || epoch != m_historyEpoch)
	{
		co_return;
	}
	m_historyLoading = false;
	if(!page)
	{
		m_history.clearRequestedPage(0);
		emit failed(page.error());
		co_return;
	}
	QList<proto::SessionInfo> shown;
	shown.reserve(page->sessions.size());
	for(proto::SessionInfo info : page->sessions)
	{
		info.live = false;
		shown.append(std::move(info));
	}
	const int total = std::max(int(shown.size()), page->total);
	if(!m_history.isPaged())
	{
		++m_historyEpoch;
		m_loadedHistoryPages.clear();
		m_loadingHistoryPages.clear();
		if(!shown.isEmpty() || total == 0)
		{
			m_loadedHistoryPages.insert(0);
		}
		m_history.resetPaged(total, HistoryPageSize);
		m_history.setPage(0, shown, total);
	}
	else
	{
		bool laterInvalidated = false;
		{
			const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
			laterInvalidated = m_history.refreshPaged(shown, total);
		}
		if(laterInvalidated)
		{
			++m_historyEpoch;
			m_loadedHistoryPages.clear();
			m_loadingHistoryPages.clear();
			if(!shown.isEmpty() || total == 0)
			{
				m_loadedHistoryPages.insert(0);
			}
		}
		else if(!shown.isEmpty() || total == 0)
		{
			m_loadedHistoryPages.insert(0);
		}
		else
		{
			m_loadedHistoryPages.remove(0);
		}
	}
	applyHistory();
	if(!m_historyLoaded)
	{
		m_historyLoaded = true;
		emit historyLoadedChanged();
	}
}

QCoro::Task<> SessionDirectory::loadHistoryPage(int page)
{
	if(page < 0)
	{
		co_return;
	}
	if(m_backend.state() != client::Backend::State::Connected || m_connection.isReadOnly() || m_historyLoading)
	{
		m_history.clearRequestedPage(page);
		co_return;
	}
	if(m_loadedHistoryPages.contains(page) || m_loadingHistoryPages.contains(page))
	{
		co_return;
	}
	const QPointer<SessionDirectory> self(this);
	const int request = m_historyRequest;
	const int epoch = m_historyEpoch;
	const int token = ++m_historyPageToken;
	const int offset = page * HistoryPageSize;
	m_loadingHistoryPages.insert(page, token);
	const auto result = co_await m_backend.client().listHistoryPage(
		m_historyCwd, HistoryPageSize, offset, m_historyCreator, m_historyQuery, true);
	if(!self || request != m_historyRequest || epoch != m_historyEpoch || m_loadingHistoryPages.value(page, 0) != token)
	{
		if(self && epoch == m_historyEpoch && m_loadingHistoryPages.value(page, 0) == token)
		{
			m_loadingHistoryPages.remove(page);
			m_history.clearRequestedPage(page);
		}
		co_return;
	}
	m_loadingHistoryPages.remove(page);
	if(!result)
	{
		m_history.clearRequestedPage(page);
		emit failed(result.error());
		co_return;
	}
	QList<proto::SessionInfo> shown;
	shown.reserve(result->sessions.size());
	for(proto::SessionInfo info : result->sessions)
	{
		info.live = false;
		shown.append(std::move(info));
	}
	if(!shown.isEmpty())
	{
		m_loadedHistoryPages.insert(page);
	}
	const int filledEnd = shown.isEmpty() ? 0 : offset + int(shown.size());
	const int total = std::max(filledEnd, result->total);
	{
		const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
		m_history.setPage(page, shown, total);
	}
	applyHistory();
}

QCoro::Task<> SessionDirectory::loadUnfilteredHistory()
{
	if(m_backend.state() != client::Backend::State::Connected || m_connection.isReadOnly())
	{
		co_return;
	}
	const QPointer<SessionDirectory> self(this);
	const int request = ++m_unfilteredHistoryRequest;
	const auto sessions = co_await m_backend.client().listHistory({}, HistoryLimit);
	if(!self || request != m_unfilteredHistoryRequest)
	{
		co_return;
	}
	if(!sessions)
	{
		emit failed(sessions.error());
		co_return;
	}
	m_persisted = *sessions;
	applyHistory();
}

void SessionDirectory::setLive(QList<proto::SessionInfo> sessions)
{
	std::ranges::sort(sessions, [](const proto::SessionInfo& a, const proto::SessionInfo& b) {
		return a.createdAt != b.createdAt ? a.createdAt > b.createdAt : a.id < b.id;
	});
	for(proto::SessionInfo& info : sessions)
	{
		info.live = true;
	}
	m_liveSessions = sessions;
	{
		const QScopedValueRollback liveGuard(m_inLiveUpdate, true);
		applyHistory();
	}
	m_live.setSessions(sessions);
	emit liveChanged();
}

// Bounded by design: retains only live sessions, the newest HistoryLimit persisted entries,
// and currently resident history pages to guarantee O(1) memory; uncached older parents fall back to id.
void SessionDirectory::rebuildKnownSessions()
{
	m_knownSessions.clear();
	for(proto::SessionInfo info : std::as_const(m_persisted))
	{
		info.live = false;
		m_knownSessions.insert(info.id, std::move(info));
	}
	for(proto::SessionInfo info : m_history.cachedPagedSessions())
	{
		info.live = false;
		m_knownSessions.insert(info.id, std::move(info));
	}
	for(proto::SessionInfo info : std::as_const(m_liveSessions))
	{
		info.live = true;
		m_knownSessions.insert(info.id, std::move(info));
	}
}

void SessionDirectory::applyHistory(bool syncPaged)
{
	QSet<QString> liveIds;
	liveIds.reserve(m_liveSessions.size());
	for(const proto::SessionInfo& liveInfo : std::as_const(m_liveSessions))
	{
		liveIds.insert(liveInfo.id);
	}
	if(syncPaged && m_history.isPaged())
	{
		const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
		for(const proto::SessionInfo& liveInfo : std::as_const(m_liveSessions))
		{
			if(m_pendingClosedHistoryIds.contains(liveInfo.id))
			{
				continue;
			}
			if(m_historyAtTop)
			{
				m_history.removePagedSession(liveInfo.id);
			}
			else if(m_history.indexOf(liveInfo.id) >= 0)
			{
				markHistoryTopStale();
			}
		}
	}
	rebuildKnownSessions();
	QList<proto::SessionInfo> shownAll;
	for(proto::SessionInfo info : std::as_const(m_persisted))
	{
		if(!liveIds.contains(info.id))
		{
			info.live = false;
			shownAll.append(std::move(info));
		}
	}
	const QList<proto::SessionInfo> known = m_knownSessions.values();
	m_history.setKnownSessions(known);
	m_choices.setKnownSessions(known);
	m_choices.setSessions(m_liveSessions + shownAll);
	emit historyUpdated();
}

void SessionDirectory::upsertPersistedSorted(proto::SessionInfo info)
{
	info.live = false;
	m_persisted.removeIf([&info](const proto::SessionInfo& item) { return item.id == info.id; });
	const auto pos = std::ranges::lower_bound(m_persisted, info, historySessionBefore);
	m_persisted.insert(pos, std::move(info));
	if(m_persisted.size() > HistoryLimit)
	{
		m_persisted.resize(HistoryLimit);
	}
}

void SessionDirectory::removePersistedById(const QString& sessionId)
{
	m_persisted.removeIf([&sessionId](const proto::SessionInfo& item) { return item.id == sessionId; });
}

void SessionDirectory::updatePersisted(const proto::SessionInfo& info)
{
	proto::SessionInfo stored = info;
	stored.live = false;
	++m_unfilteredHistoryRequest;
	upsertPersistedSorted(stored);
	if(m_history.isPaged())
	{
		if(m_historyAtTop)
		{
			const bool matches = !hasSidebarFilter() || m_history.matchesSession(stored);
			const bool inLoaded = m_history.indexOf(stored.id) >= 0;
			if(matches)
			{
				const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
				m_history.upsertPagedSession(stored, std::nullopt);
				if(m_history.isPageCached(0))
				{
					m_loadedHistoryPages.insert(0);
				}
				if(hasSidebarFilter() && !inLoaded && m_history.count() > HistoryPageSize)
				{
					markHistoryTopStale();
				}
			}
			else if(inLoaded)
			{
				const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
				m_history.removePagedSession(stored.id);
				if(m_history.count() == 0)
				{
					m_loadedHistoryPages.insert(0);
				}
			}
		}
		else
		{
			markHistoryTopStale();
		}
	}
	applyHistory(false);
}

void SessionDirectory::handleHistoryChanged(const proto::HistoryChangedFrame& frame)
{
	emit historyInvalidated();

	if(!frame.change.has_value())
	{
		m_closeFallbackTimer.stop();
		m_awaitingCloseHistoryIds.clear();
		m_historyStaleTop = false;
		refreshHistory(true);
		return;
	}

	const proto::HistoryChange& change = *frame.change;
	using Kind = proto::HistoryChange::Kind;
	if(change.kind == Kind::Reload
	   || ((change.kind == Kind::Upserted || change.kind == Kind::Pinned) && !change.session.has_value())
	   || (change.kind == Kind::Deleted && change.sessionId.isEmpty()))
	{
		m_closeFallbackTimer.stop();
		m_awaitingCloseHistoryIds.clear();
		m_historyStaleTop = false;
		refreshHistory(true);
		return;
	}

	++m_unfilteredHistoryRequest;

	if(change.kind == Kind::Deleted)
	{
		if(m_awaitingCloseHistoryIds.remove(change.sessionId) && m_awaitingCloseHistoryIds.isEmpty())
		{
			m_closeFallbackTimer.stop();
		}
		std::optional<proto::SessionInfo> prevPersisted;
		for(const proto::SessionInfo& item : std::as_const(m_persisted))
		{
			if(item.id == change.sessionId)
			{
				prevPersisted = item;
				break;
			}
		}
		removePersistedById(change.sessionId);
		if(m_live.contains(change.sessionId))
		{
			m_pendingClosedHistoryIds.insert(change.sessionId);
		}
		if(m_history.isPaged())
		{
			if(!hasSidebarFilter())
			{
				if(m_historyAtTop)
				{
					const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
					m_history.removePagedSession(change.sessionId, frame.total);
					if(m_history.count() == 0)
					{
						m_loadedHistoryPages.insert(0);
					}
				}
				else
				{
					if(frame.total.has_value())
					{
						const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
						m_history.setPagedTotal(*frame.total);
					}
					markHistoryTopStale();
				}
			}
			else
			{
				if(m_historyAtTop)
				{
					const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
					const bool removed = m_history.removePagedSession(change.sessionId);
					if(!removed && prevPersisted.has_value() && m_history.matchesSession(*prevPersisted) && m_history.count() > 0)
					{
						m_history.setPagedTotal(m_history.count() - 1);
					}
					else if(!removed && !prevPersisted.has_value())
					{
						markHistoryTopStale();
					}
					if(m_history.count() == 0)
					{
						m_loadedHistoryPages.insert(0);
					}
				}
				else
				{
					markHistoryTopStale();
				}
			}
		}
		applyHistory(false);
		return;
	}

	proto::SessionInfo stored = *change.session;
	stored.live = false;
	if(change.kind == Kind::Upserted)
	{
		if(m_awaitingCloseHistoryIds.remove(stored.id) && m_awaitingCloseHistoryIds.isEmpty())
		{
			m_closeFallbackTimer.stop();
		}
		if(m_live.contains(stored.id))
		{
			m_pendingClosedHistoryIds.insert(stored.id);
		}
	}
	upsertPersistedSorted(stored);
	if(m_history.isPaged())
	{
		if(!hasSidebarFilter())
		{
			if(m_historyAtTop)
			{
				const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
				m_history.upsertPagedSession(stored, frame.total);
				if(m_history.isPageCached(0))
				{
					m_loadedHistoryPages.insert(0);
				}
			}
			else
			{
				if(frame.total.has_value())
				{
					const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
					m_history.setPagedTotal(*frame.total);
				}
				markHistoryTopStale();
			}
		}
		else
		{
			if(m_historyAtTop)
			{
				const bool matches = m_history.matchesSession(stored);
				const bool inLoaded = m_history.indexOf(stored.id) >= 0;
				if(matches)
				{
					const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
					m_history.upsertPagedSession(stored, std::nullopt);
					if(m_history.isPageCached(0))
					{
						m_loadedHistoryPages.insert(0);
					}
					if(!inLoaded && m_history.count() > HistoryPageSize)
					{
						markHistoryTopStale();
					}
				}
				else if(inLoaded)
				{
					const QScopedValueRollback refreshGuard(m_inHistoryRefresh, true);
					m_history.removePagedSession(stored.id);
					if(m_history.count() == 0)
					{
						m_loadedHistoryPages.insert(0);
					}
				}
			}
			else
			{
				markHistoryTopStale();
			}
		}
	}
	applyHistory(false);
}

void SessionDirectory::onFrame(const proto::ServerFrame& frame)
{
	if(const auto* sessions = std::get_if<proto::SessionsFrame>(&frame))
	{
		QSet<QString> oldLiveIds;
		oldLiveIds.reserve(m_liveSessions.size());
		for(const proto::SessionInfo& live : std::as_const(m_liveSessions))
		{
			oldLiveIds.insert(live.id);
		}
		QSet<QString> newLiveIds;
		newLiveIds.reserve(sessions->sessions.size());
		for(const proto::SessionInfo& info : sessions->sessions)
		{
			newLiveIds.insert(info.id);
			m_pendingClosedHistoryIds.remove(info.id);
			m_awaitingCloseHistoryIds.remove(info.id);
		}
		bool unnotifiedClose = false;
		for(const QString& oldId : std::as_const(oldLiveIds))
		{
			if(!newLiveIds.contains(oldId))
			{
				if(!m_pendingClosedHistoryIds.remove(oldId))
				{
					m_awaitingCloseHistoryIds.insert(oldId);
					unnotifiedClose = true;
				}
			}
		}
		setLive(sessions->sessions);
		if(!m_connection.isReadOnly())
		{
			if(unnotifiedClose)
			{
				m_closeFallbackTimer.start();
			}
			else if(m_awaitingCloseHistoryIds.isEmpty())
			{
				m_closeFallbackTimer.stop();
			}
		}
		return;
	}
	if(const auto* historyChanged = std::get_if<proto::HistoryChangedFrame>(&frame))
	{
		if(!m_connection.isReadOnly())
		{
			handleHistoryChanged(*historyChanged);
		}
		return;
	}
	if(const auto* eventFrame = std::get_if<proto::EventFrame>(&frame))
	{
		if(const auto* infoEvent = std::get_if<proto::InfoEvent>(&eventFrame->event))
		{
			if(!infoEvent->info.id.isEmpty() && infoEvent->info.id == eventFrame->sessionId)
			{
				updateAttached(infoEvent->info.id, infoEvent->info.attached);
			}
		}
	}
}

} // namespace refgui::workspace
