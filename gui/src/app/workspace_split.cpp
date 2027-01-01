// Split view: tiles of the live sessions nobody is attached to, as in the TUI.
#include "app/workspace.h"

#include "workspace/toast_text.h"

#include <QPointer>

#include <algorithm>
#include <optional>
#include <utility>

using refgui::client::Result;
using namespace Qt::StringLiterals;
namespace
{
bool matchesSplitFilter(const refgui::proto::SessionInfo& info, const QString& filter)
{
	if(filter == u"user"_s)
	{
		return !info.parent || info.parent->isEmpty();
	}
	if(filter != u"all"_s && !filter.isEmpty())
	{
		return info.parent && *info.parent == filter;
	}
	return true;
}

// The `parent` of `info`, or none when `info` is a root task.
std::optional<QString> parentOf(const refgui::proto::SessionInfo& info)
{
	if(!info.parent || info.parent->isEmpty())
	{
		return std::nullopt;
	}
	return *info.parent;
}

// The ids of the ancestors of `info`, from its direct parent up to the root task, as the TUI's
// split::ancestor_ids: the walk ends at a session without a parent, at an id nobody knows (which
// stands as the root) or where the chain forms a cycle.
QStringList ancestorIds(const refgui::proto::SessionInfo& info, const refgui::workspace::SessionDirectory& directory)
{
	QStringList ids;
	QSet<QString> visited{info.id};
	std::optional<QString> next = parentOf(info);
	while(next)
	{
		if(visited.contains(*next))
		{
			break;
		}
		visited.insert(*next);
		ids.append(*next);
		const refgui::proto::SessionInfo* ancestor = directory.findAny(*next);
		next = ancestor != nullptr ? parentOf(*ancestor) : std::nullopt;
	}
	return ids;
}

// Puts split tiles in reading order so that a task tree reads as one block, as the TUI and the Web
// UI order theirs. Tiles are grouped by root task, following `parent` through the directory whether
// or not the ancestors have a tile of their own; the groups go by their oldest tile, then the
// root id. Inside a group the tree is walked depth-first through every known session, so that
// the tiles spawned under a session without a tile of its own (closed, current, or open in
// another window) stay together; siblings go by creation time, then id:
//
//   root ── a ── a1, a2           a1, a2, b1
//         └─ b ── b1     becomes
//
// (`root`, `a` and `b` have no tile; a1 is older and a2 younger than b1.) Sorting by each tile's
// path (its known ancestors from the top down, then itself) gives that order, since a parent's
// path is the prefix of its children's.
QStringList orderTileIds(const QList<const refgui::proto::SessionInfo*>& tiles, const refgui::workspace::SessionDirectory& directory)
{
	using Key = std::pair<qint64, QString>; // creation time, then id
	const auto creationKey = [](const refgui::proto::SessionInfo* info) { return Key{info->createdAt, info->id}; };
	struct Placed
	{
		QString root;
		QList<Key> path;
		const refgui::proto::SessionInfo* tile;
	};
	QHash<QString, qint64> oldest; // creation time of the oldest tile of each root task's group
	QList<Placed> placed;
	for(const refgui::proto::SessionInfo* info : tiles)
	{
		const QStringList ancestors = ancestorIds(*info, directory);
		QList<Key> path;
		for(auto it = ancestors.crbegin(); it != ancestors.crend(); ++it)
		{
			if(const refgui::proto::SessionInfo* ancestor = directory.findAny(*it))
			{
				path.append(creationKey(ancestor));
			}
		}
		path.append(creationKey(info));
		const QString& root = ancestors.isEmpty() ? info->id : ancestors.last();
		if(!oldest.contains(root) || info->createdAt < oldest.value(root))
		{
			oldest.insert(root, info->createdAt);
		}
		placed.append({root, path, info});
	}
	std::ranges::sort(placed, [&oldest](const Placed& a, const Placed& b) {
		const Key groupA{oldest.value(a.root), a.root};
		const Key groupB{oldest.value(b.root), b.root};
		if(groupA != groupB)
		{
			return groupA < groupB;
		}
		return std::lexicographical_compare(a.path.cbegin(), a.path.cend(), b.path.cbegin(), b.path.cend());
	});
	QStringList ids;
	ids.reserve(placed.size());
	for(const Placed& entry : std::as_const(placed))
	{
		ids.append(entry.tile->id);
	}
	return ids;
}
} // namespace

void Workspace::toggleSplit()
{
	if(m_readOnly)
	{
		if(!m_split)
		{
			enterSplit();
		}
		return;
	}
	if(m_split)
	{
		leaveSplit();
		return;
	}
	enterSplit();
}

// The current session stays attached in the foreground (hidden while split view is on);
// WatchAll brings events for the live sessions.
QCoro::Task<> Workspace::enterSplit()
{
	const QPointer<Workspace> self(this);
	m_lastSplitRetained.clear();
	m_tileAttachQueue.clear();
	++m_showSerial;
	++m_zoomSerial;
	m_split = true;
	emit splitViewChanged();
	syncTiles();
	const Result<void> watching = co_await m_directory.setWatchAll(true);
	if(!self)
	{
		co_return;
	}
	toastFailure(watching);
	if(!m_split)
	{
		co_return; // left again while the requests were out
	}
	syncTiles();
	emit visibleSessionIdsChanged();
	updateCommandContext();
}

// The current session (or the zoomed tile, or `openId`) comes back to the foreground; the others are let go.
QCoro::Task<> Workspace::leaveSplit(bool adoptZoomed, QString openId, QVariantMap target)
{
	if(m_readOnly)
	{
		co_return;
	}
	const QPointer<Workspace> self(this);
	ChatSession* handedOver = adoptZoomed && openId.isEmpty() && !m_zoomed.isEmpty() && !m_leaving.contains(m_zoomed)
	                              ? session(m_zoomed)
	                              : nullptr;
	if(handedOver != nullptr && handedOver != m_current)
	{
		++m_showSerial;
		m_current = handedOver;
		emit currentChanged();
	}

	m_split = false;
	++m_zoomSerial;
	const bool wasZoomed = !m_zoomed.isEmpty();
	m_zoomed.clear();
	setFocusedTile({});
	m_stage.setRetainedIds({});
	m_tiles.setTiles({});
	m_directory.live().setTileIds({});
	m_tileAttachQueue.clear();
	m_lastSplitRetained.clear();
	updateHighlight();
	if(wasZoomed)
	{
		emit zoomedChanged();
	}
	emit splitViewChanged();
	emit visibleSessionIdsChanged();
	updateCommandContext();

	bool openOk = true;
	if(!openId.isEmpty() && openId != currentId())
	{
		auto task = show(openId);
		const int serial = m_showSerial;
		const Result<void> shown = co_await std::move(task);
		if(!self)
		{
			co_return;
		}
		openOk = serial == m_showSerial && !toastFailure(shown);
	}
	if(m_split)
	{
		co_return;
	}
	if(m_current != nullptr && !m_current->isForeground())
	{
		const QPointer<ChatSession> currentPtr(m_current);
		const int serial = m_showSerial;
		const QString id = m_current->sessionId();
		const auto stillCurrent = [self, serial, id, currentPtr]() {
			return self && !self->m_split && serial == self->m_showSerial && self->m_current == currentPtr
			       && !self->m_leaving.contains(id) && self->m_chats.value(id) == currentPtr;
		};
		const Result<void> resumed = co_await m_current->attach(true, std::nullopt, stillCurrent);
		if(!self)
		{
			co_return;
		}
		if(stillCurrent() && toastFailure(resumed) && m_current != nullptr && m_current->sessionId() == openId)
		{
			openOk = false;
		}
	}
	if(m_split)
	{
		co_return;
	}
	if(openOk && !openId.isEmpty() && hasJumpTarget(target) && m_current != nullptr && m_current->sessionId() == openId)
	{
		m_current->jumpToTarget(target);
	}
	const Result<void> watching = co_await m_directory.setWatchAll(false);
	if(!self)
	{
		co_return;
	}
	toastFailure(watching);
	if(m_split)
	{
		co_return;
	}
	for(ChatSession* other : std::as_const(m_chats))
	{
		if(other != nullptr && other != m_current && other->isAttached() && !m_leaving.contains(other->sessionId()))
		{
			detachUnwaited(other);
		}
	}
}

bool Workspace::isUnzooming(const QString& sessionId) const
{
	return m_unzooming.value(sessionId, 0) > 0;
}

void Workspace::beginUnzooming(const QString& sessionId)
{
	++m_unzooming[sessionId];
}

void Workspace::endUnzooming(const QString& sessionId)
{
	auto it = m_unzooming.find(sessionId);
	if(it != m_unzooming.end() && --(*it) <= 0)
	{
		m_unzooming.erase(it);
	}
}

// Live, free background sessions excluding the current and leaving ones, grouped by task tree.
QStringList Workspace::collectTileIds(bool applyFilter) const
{
	QList<const refgui::proto::SessionInfo*> infos;
	const QString currentSessionId = currentId();
	for(const refgui::proto::SessionInfo& info : m_directory.liveSessions())
	{
		if(info.id == currentSessionId || m_leaving.contains(info.id))
		{
			continue;
		}
		if(applyFilter && !matchesSplitFilter(info, m_splitFilter))
		{
			continue;
		}
		// While unzooming, the backend still counts the session as foreground until detach is answered.
		const bool free = m_readOnly || info.attached == 0 || info.id == m_zoomed || isUnzooming(info.id);
		if(info.live && free)
		{
			infos.append(&info);
		}
	}
	return orderTileIds(infos, m_directory);
}

QStringList Workspace::backgroundTileIds() const
{
	return collectTileIds(false);
}

QStringList Workspace::wantedTileIds() const
{
	return collectTileIds(true);
}

QString Workspace::splitFilterLabel() const
{
	if(m_splitFilter.isEmpty() || m_splitFilter == u"all"_s || m_splitFilter == u"user"_s)
	{
		return {};
	}
	return m_directory.sessionLabel(m_splitFilter);
}

QVariantList Workspace::splitCreators() const
{
	QVariantList result;
	QSet<QString> seen;
	for(const refgui::proto::SessionInfo& info : m_directory.liveSessions())
	{
		if(info.id == currentId())
		{
			continue;
		}
		const bool free = m_readOnly || info.attached == 0 || info.id == m_zoomed || isUnzooming(info.id);
		if(!info.live || !free || !info.parent || info.parent->isEmpty())
		{
			continue;
		}
		const QString& parentId = *info.parent;
		if(seen.contains(parentId))
		{
			continue;
		}
		seen.insert(parentId);
		result.append(QVariantMap{{u"id"_s, parentId}, {u"name"_s, m_directory.sessionLabel(parentId)}});
	}
	return result;
}

void Workspace::setSplitFilter(const QString& filter)
{
	QString next = filter.trimmed();
	if(next.isEmpty())
	{
		next = u"all"_s;
	}
	if(next == m_splitFilter)
	{
		return;
	}
	m_splitFilter = next;
	emit splitFilterChanged();
	if(m_split)
	{
		syncTiles();
	}
}

// Makes the tiles what they should be: new ones are attached as watchers, ones that left are let go.
void Workspace::syncTiles()
{
	if(!m_split)
	{
		return;
	}
	const QStringList wanted = wantedTileIds();
	if(!m_zoomed.isEmpty() && !wanted.contains(m_zoomed))
	{
		if(m_leaving.contains(m_zoomed))
		{
			++m_zoomSerial;
			m_zoomed.clear();
			emit zoomedChanged();
			updateCommandContext();
		}
		else
		{
			unzoom();
		}
	}
	const QStringList allBackground = backgroundTileIds();
	const QSet<QString> retained(allBackground.begin(), allBackground.end());
	if(retained != m_lastSplitRetained)
	{
		m_lastSplitRetained = retained;
		m_stage.setRetainedIds(retained);
	}

	const QList<ChatSession*> currentTiles = m_tiles.tiles();
	bool tilesChanged = currentTiles.size() != wanted.size();
	if(!tilesChanged)
	{
		for(qsizetype i = 0; i < wanted.size(); ++i)
		{
			if(currentTiles[i] == nullptr || currentTiles[i] != findSession(wanted[i]))
			{
				tilesChanged = true;
				break;
			}
		}
	}
	if(tilesChanged)
	{
		QList<ChatSession*> tiles;
		tiles.reserve(wanted.size());
		for(const QString& id : wanted)
		{
			tiles.append(&chat(id));
		}
		m_tiles.setTiles(tiles);
		m_directory.live().setTileIds(wanted);
		if(!m_focusedTile.isEmpty() && m_tiles.indexOf(m_focusedTile) < 0)
		{
			setFocusedTile({});
		}
		emit visibleSessionIdsChanged();
	}

	for(ChatSession* tile : m_tiles.tiles())
	{
		const QString id = tile->sessionId();
		if(!tile->isAttached() && !tile->isAttaching() && id != m_zoomed && !m_tileAttaching.contains(id) && !m_tileAttachQueue.contains(id))
		{
			m_tileAttachQueue.append(id);
		}
	}
	drainTileAttachQueue();

	for(ChatSession* other : std::as_const(m_chats))
	{
		const QString otherId = other->sessionId();
		const bool shouldDetachFromTiles = other->isAttached() && !retained.contains(otherId) && other != m_current && !m_leaving.contains(otherId);
		if(shouldDetachFromTiles)
		{
			detachUnwaited(other);
		}
	}
}

// Orders the tiles again for a change in the known history, which only their order depends on. Which
// sessions are tiles waits for the next live update: until the backend lists its sessions again, the
// directory still counts a session that was just put in the background as attached.
void Workspace::reorderTiles()
{
	if(!m_split)
	{
		return;
	}
	const QList<ChatSession*> current = m_tiles.tiles();
	QList<const refgui::proto::SessionInfo*> infos;
	QStringList currentIds;
	for(const ChatSession* tile : current)
	{
		// The session's info as the directory lists it: a tile still attaching has none of its own yet.
		infos.append(m_directory.find(tile->sessionId()));
		currentIds.append(tile->sessionId());
	}
	const QStringList ordered = orderTileIds(infos, m_directory);
	if(ordered == currentIds)
	{
		return;
	}
	QList<ChatSession*> tiles;
	tiles.reserve(ordered.size());
	for(const QString& id : ordered)
	{
		tiles.append(findSession(id));
	}
	m_tiles.setTiles(tiles);
	m_directory.live().setTileIds(ordered);
	emit visibleSessionIdsChanged();
}

void Workspace::drainTileAttachQueue()
{
	while(m_split && m_tileAttaching.size() < MaxConcurrentTileAttaches && !m_tileAttachQueue.isEmpty())
	{
		const QString id = m_tileAttachQueue.takeFirst();
		if(m_tiles.indexOf(id) < 0 || m_leaving.contains(id) || id == m_zoomed || m_tileAttaching.contains(id))
		{
			continue;
		}
		ChatSession* tile = findSession(id);
		if(tile == nullptr || tile->isAttached() || tile->isAttaching())
		{
			continue;
		}
		attachTile(tile);
	}
}

QCoro::Task<> Workspace::attachTile(ChatSession* tile)
{
	const QPointer<Workspace> self(this);
	const QPointer<ChatSession> tilePtr(tile);
	const QString id = tile->sessionId();
	m_tileAttaching.insert(id);
	const auto stillCurrent = [self, id, tilePtr]() {
		return self && self->m_split && self->m_tiles.indexOf(id) >= 0 && self->m_zoomed != id
		       && !self->m_leaving.contains(id) && self->m_chats.value(id) == tilePtr;
	};
	auto attachOp = tile->attach(false, std::nullopt, stillCurrent);
	const quint64 attachGen = tile->attachGeneration();
	const Result<void> attached = co_await std::move(attachOp);
	if(!self)
	{
		co_return;
	}
	m_tileAttaching.remove(id);
	const bool superseded = !stillCurrent() || (tilePtr && tilePtr->attachGeneration() != attachGen);
	if(superseded)
	{
		drainTileAttachQueue();
		if(attached && m_connection.isConnected())
		{
			const bool stillNeeded = (m_current != nullptr && m_current->sessionId() == id)
			                         || (m_split && (m_tiles.indexOf(id) >= 0 || backgroundTileIds().contains(id)) && !m_leaving.contains(id))
			                         || (tilePtr && tilePtr->isAttachingCurrent());
			if(!stillNeeded && !m_leaving.contains(id))
			{
				const Result<void> detached = co_await m_connection.backend().client().detach(id);
				if(!self)
				{
					co_return;
				}
				logDropped(detached, "detach"_L1, id);
			}
		}
		if(m_split && m_tiles.indexOf(id) >= 0 && !m_leaving.contains(id))
		{
			syncTiles();
		}
		co_return;
	}
	if(!attached)
	{
		toast(refgui::workspace::ToastLevel::Error, refgui::workspace::toastText(u"%1: %2"_s.arg(nameOf(id), refgui::workspace::oneLine(attached.error()))));
	}
	drainTileAttachQueue();
}

void Workspace::setFocusedTile(const QString& sessionId)
{
	if(sessionId == m_focusedTile)
	{
		return;
	}
	m_focusedTile = sessionId;
	updateHighlight();
	emit focusedTileChanged();
	updateCommandContext();
}

void Workspace::focusTile(const QString& sessionId)
{
	if(!m_split)
	{
		return;
	}
	if(sessionId.isEmpty() || m_tiles.indexOf(sessionId) >= 0)
	{
		setFocusedTile(sessionId);
	}
}

void Workspace::zoomTile(const QString& sessionId)
{
	if(!m_split || m_tiles.indexOf(sessionId) < 0 || sessionId == m_zoomed)
	{
		return;
	}
	zoomTask(sessionId);
}

QCoro::Task<> Workspace::zoomTask(QString sessionId)
{
	const QPointer<Workspace> self(this);
	const quint64 zoomGen = ++m_zoomSerial;
	if(ChatSession* previous = session(m_zoomed); previous != nullptr && previous->isAttached())
	{
		const QString previousId = previous->sessionId();
		beginUnzooming(previousId);
		const Result<void> bg = co_await previous->background();
		if(!self)
		{
			co_return;
		}
		endUnzooming(previousId);
		logDropped(bg, "background"_L1, previousId);
		if(!m_split || zoomGen != m_zoomSerial)
		{
			co_return;
		}
	}
	ChatSession* zoomed = session(sessionId);
	if(zoomed == nullptr || m_tiles.indexOf(sessionId) < 0)
	{
		if(!m_zoomed.isEmpty())
		{
			m_zoomed.clear();
			emit zoomedChanged();
			emit visibleSessionIdsChanged();
			updateCommandContext();
		}
		co_return; // closed meanwhile
	}
	m_zoomed = sessionId;
	setFocusedTile(sessionId);
	emit zoomedChanged();
	emit visibleSessionIdsChanged();
	updateCommandContext();
	const QPointer<ChatSession> zoomedPtr(zoomed);
	const auto stillCurrent = [self, zoomGen, sessionId, zoomedPtr]() {
		return self && self->m_split && zoomGen == self->m_zoomSerial && self->m_zoomed == sessionId
		       && self->m_tiles.indexOf(sessionId) >= 0 && !self->m_leaving.contains(sessionId)
		       && self->m_chats.value(sessionId) == zoomedPtr;
	};
	auto attachOp = zoomed->attach(true, std::nullopt, stillCurrent);
	const quint64 attachGen = zoomed->attachGeneration();
	const Result<void> attached = co_await std::move(attachOp);
	if(!self)
	{
		co_return;
	}
	const bool superseded = !stillCurrent() || (zoomedPtr && zoomedPtr->attachGeneration() != attachGen);
	if(superseded)
	{
		bool unzoomed = false;
		if(attached && m_connection.isConnected())
		{
			const bool stillForegroundNeeded = (m_current != nullptr && m_current->sessionId() == sessionId)
			                                   || (m_split && m_zoomed == sessionId);
			const bool newerAttachInFlight = zoomedPtr && zoomedPtr->isAttachingCurrent();
			if(!stillForegroundNeeded && !newerAttachInFlight)
			{
				const bool retainedTile = m_split && (m_tiles.indexOf(sessionId) >= 0 || backgroundTileIds().contains(sessionId))
				                          && !m_leaving.contains(sessionId);
				if(retainedTile)
				{
					if(!isUnzooming(sessionId))
					{
						if(zoomedPtr && zoomedPtr->isAttached())
						{
							beginUnzooming(sessionId);
							unzoomed = true;
							const Result<void> bg = co_await zoomedPtr->background();
							if(!self)
							{
								co_return;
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
								co_return;
							}
							logDropped(detached, "detach"_L1, sessionId);
						}
					}
				}
				else if(!m_leaving.contains(sessionId))
				{
					if(zoomedPtr && zoomedPtr->isAttached())
					{
						const Result<void> detached = co_await zoomedPtr->detach();
						if(!self)
						{
							co_return;
						}
						logDropped(detached, "detach"_L1, sessionId);
					}
					else
					{
						const Result<void> detached = co_await m_connection.backend().client().detach(sessionId);
						if(!self)
						{
							co_return;
						}
						logDropped(detached, "detach"_L1, sessionId);
					}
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
		co_return;
	}
	toastFailure(attached);
	if(!attached && m_zoomed == sessionId && (session(sessionId) == nullptr || !session(sessionId)->isForeground()))
	{
		m_zoomed.clear();
		emit zoomedChanged();
		emit visibleSessionIdsChanged();
		updateCommandContext();
		if(m_split && m_tiles.indexOf(sessionId) >= 0 && !m_leaving.contains(sessionId))
		{
			syncTiles();
		}
	}
}

void Workspace::unzoom()
{
	if(m_zoomed.isEmpty())
	{
		return;
	}
	unzoomTask();
}

// A zoomed session was in the foreground; back in its tile it watches again.
QCoro::Task<> Workspace::unzoomTask()
{
	const QPointer<Workspace> self(this);
	++m_zoomSerial;
	const QString id = std::exchange(m_zoomed, QString());
	emit zoomedChanged();
	emit visibleSessionIdsChanged();
	updateCommandContext();
	ChatSession* tile = session(id);
	if(tile != nullptr && tile->isAttached())
	{
		// Until the answer, the backend counts the session as attached in the foreground, and an update of
		// its session list would take the tile away.
		beginUnzooming(id);
		const Result<void> bg = co_await tile->background();
		if(!self)
		{
			co_return;
		}
		endUnzooming(id);
		logDropped(bg, "background"_L1, id);
	}
}
