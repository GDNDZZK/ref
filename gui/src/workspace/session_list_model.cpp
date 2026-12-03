#include "workspace/session_list_model.h"

#include "proto/todo_progress.h"
#include "workspace/toast_text.h"

#include <QMetaObject>
#include <QSet>
#include <algorithm>
#include <array>
using namespace Qt::StringLiterals;

namespace refgui::workspace
{

namespace
{

using State = proto::SessionStatus::State;

QString stateName(State state)
{
	switch(state)
	{
	case State::Idle:
		return QStringLiteral("idle");
	case State::Busy:
		return QStringLiteral("thinking");
	case State::Running:
		return QStringLiteral("running");
	case State::WaitingPermission:
		return QStringLiteral("waiting_permission");
	case State::WaitingQuestion:
		return QStringLiteral("waiting_question");
	case State::Retrying:
		return QStringLiteral("retrying");
	case State::Compacting:
		return QStringLiteral("compacting");
	}
	Q_UNREACHABLE_RETURN(QString());
}

QString lastComponent(const QString& path)
{
	qsizetype end = path.size();
	while(end > 1 && (path[end - 1] == u'/' || path[end - 1] == u'\\'))
	{
		--end;
	}
	const qsizetype start = std::max(path.lastIndexOf(u'/', end - 1), path.lastIndexOf(u'\\', end - 1)) + 1;
	const QString name = path.sliced(start, end - start);
	return name.isEmpty() ? path : name;
}

// Unified label across live and stored sessions: title (one line), else name, else directory, else id.
QString displayTitle(const QString& id, const QString& title, const QString& name, const QString& cwd)
{
	if(const QString oneLineTitle = oneLine(title); !oneLineTitle.isEmpty())
	{
		return oneLineTitle;
	}
	if(const QString trimmedName = name.trimmed(); !trimmedName.isEmpty())
	{
		return trimmedName;
	}
	if(const QString dir = lastComponent(cwd); !dir.isEmpty())
	{
		return dir;
	}
	return id;
}

constexpr std::size_t RootPaletteSize = 7;

std::size_t hashRootId(const QString& rootId)
{
	constexpr quint32 HashMultiplier = 31;
	quint32 hash = 0;
	for(const QChar ch : rootId)
	{
		hash = hash * HashMultiplier + static_cast<quint32>(ch.unicode());
	}
	return static_cast<std::size_t>(hash % static_cast<quint32>(RootPaletteSize));
}

QHash<QString, int> assignRootColorIndices(const QSet<QString>& rootIds)
{
	QHash<QString, int> assigned;
	if(rootIds.isEmpty())
	{
		return assigned;
	}
	QStringList sorted(rootIds.cbegin(), rootIds.cend());
	std::ranges::sort(sorted);

	std::array<int, RootPaletteSize> used{};
	assigned.reserve(sorted.size());
	for(const QString& rootId : std::as_const(sorted))
	{
		if(rootId.isEmpty())
		{
			continue;
		}
		const std::size_t preferred = hashRootId(rootId);
		const int minUsed = *std::ranges::min_element(used);
		std::size_t chosen = preferred;
		for(std::size_t offset = 0; offset < RootPaletteSize; ++offset)
		{
			const std::size_t slot = (preferred + offset) % RootPaletteSize;
			if(used[slot] == minUsed)
			{
				chosen = slot;
				break;
			}
		}
		++used[chosen];
		assigned.insert(rootId, static_cast<int>(chosen));
	}
	return assigned;
}

} // namespace

SessionListModel::SessionListModel(QObject* parent)
	: QAbstractListModel(parent)
{
}

SessionListModel::Row SessionListModel::toRow(const proto::SessionInfo& info) const
{
	Row row;
	row.id = info.id;
	row.name = info.name;
	row.title = info.title;
	row.cwd = info.cwd;
	row.agent = info.agent;
	row.modelLabel = info.model.variant ? info.model.model + u" · "_s + *info.model.variant : info.model.model;
	row.provider = info.model.provider;
	row.modelId = info.model.model;
	row.variant = info.model.variant.value_or(QString());
	row.state = info.status.state;
	row.busySince = info.busySince.value_or(0);
	row.updatedAt = info.updatedAt;
	row.createdAt = info.createdAt;
	const proto::TodoProgress progress = proto::todoProgress(info.todos);
	row.todoDone = progress.done;
	row.todoTotal = progress.total;
	row.lastError = info.lastError.value_or(QString());
	row.attached = int(info.attached);
	row.live = info.live;
	row.pinned = info.isPinned();
	row.pinnedAt = info.pinnedAt.value_or(0);
	row.parentId = info.parent.value_or(QString());
	if(!row.parentId.isEmpty())
	{
		if(const proto::SessionInfo* creator = findKnown(row.parentId))
		{
			row.creatorName = displayTitle(creator->id, creator->title, creator->name, creator->cwd);
			row.creatorRawName = creator->name;
			row.creatorTitle = creator->title;
		}
		else
		{
			row.creatorName = row.parentId;
		}
		QSet<QString> visited{info.id};
		QString currentId = row.parentId;
		while(!currentId.isEmpty() && !visited.contains(currentId))
		{
			visited.insert(currentId);
			const proto::SessionInfo* ancestor = findKnown(currentId);
			if(ancestor == nullptr || !ancestor->parent || ancestor->parent->isEmpty())
			{
				break;
			}
			currentId = *ancestor->parent;
		}
		const proto::SessionInfo* root = findKnown(currentId);
		row.rootId = currentId;
		row.rootName = root != nullptr ? displayTitle(root->id, root->title, root->name, root->cwd) : currentId;
	}
	row.loaded = true;
	return row;
}

bool SessionListModel::matchesFilter(const Row& row) const
{
	if(!m_cwdFilter.isEmpty() && row.cwd != m_cwdFilter)
	{
		return false;
	}
	switch(m_creatorFilter)
	{
	case CreatorFilter::All:
		break;
	case CreatorFilter::UserCreated:
		if(!row.parentId.isEmpty())
		{
			return false;
		}
		break;
	case CreatorFilter::ByCreator:
		if(row.parentId != m_creatorId)
		{
			return false;
		}
		break;
	}
	if(m_filter.isEmpty())
	{
		return true;
	}
	for(const QString& field : {row.title, row.name, row.cwd, row.id, row.parentId, row.creatorName, row.creatorRawName, row.creatorTitle})
	{
		if(field.contains(m_filter, Qt::CaseInsensitive))
		{
			return true;
		}
	}
	return false;
}
bool SessionListModel::before(const Row& a, const Row& b) const
{
	if(a.live != b.live)
	{
		return a.live;
	}
	if(a.pinned != b.pinned)
	{
		return a.pinned;
	}
	if(a.live && !m_liveOrder.isEmpty())
	{
		const int orderA = m_liveOrder.value(a.id, -1);
		const int orderB = m_liveOrder.value(b.id, -1);
		if(orderA != orderB)
		{
			if(orderA < 0)
			{
				return true;
			}
			if(orderB < 0)
			{
				return false;
			}
			return orderA < orderB;
		}
	}
	if(a.pinned && b.pinned && a.pinnedAt != b.pinnedAt)
	{
		return a.pinnedAt > b.pinnedAt;
	}
	const qint64 left = a.live ? a.createdAt : a.updatedAt;
	const qint64 right = a.live ? b.createdAt : b.updatedAt;
	if(left != right)
	{
		return left > right;
	}
	return a.id < b.id;
}

void SessionListModel::setSessions(const QList<proto::SessionInfo>& sessions)
{
	m_paged = false;
	m_pagedTotal = 0;
	m_requestedPages.clear();
	m_all.clear();
	for(const proto::SessionInfo& info : sessions)
	{
		m_all.insert(info.id, info);
	}
	rebuild();
}

void SessionListModel::resetPaged(int total, int pageSize)
{
	const int oldCount = count();
	const int oldPinnedCount = m_pinnedCount;
	beginResetModel();
	m_paged = true;
	m_pageSize = std::max(1, pageSize);
	m_pagedTotal = std::max(0, total);
	m_all.clear();
	m_rows.clear();
	m_rows.resize(m_pagedTotal);
	m_requestedPages.clear();
	m_liveRootColorIndices.clear();
	m_allRootColorIndices.clear();
	m_pinnedCount = 0;
	endResetModel();
	if(count() != oldCount)
	{
		emit countChanged();
	}
	if(m_pinnedCount != oldPinnedCount)
	{
		emit pinnedCountChanged();
	}
}

void SessionListModel::setPage(int page, const QList<proto::SessionInfo>& sessions, int total)
{
	if(!m_paged || page < 0)
	{
		return;
	}
	const int offset = page * m_pageSize;
	const int filledEnd = sessions.isEmpty() ? 0 : offset + int(sessions.size());
	const int nextTotal = total >= 0 ? std::max(total, filledEnd) : std::max(m_pagedTotal, filledEnd);
	if(nextTotal > m_pagedTotal)
	{
		beginInsertRows({}, m_pagedTotal, nextTotal - 1);
		m_rows.resize(nextTotal);
		m_pagedTotal = nextTotal;
		endInsertRows();
		emit countChanged();
	}
	else if(nextTotal < m_pagedTotal)
	{
		beginRemoveRows({}, nextTotal, m_pagedTotal - 1);
		for(int i = nextTotal; i < m_pagedTotal; ++i)
		{
			if(m_rows[i].loaded)
			{
				m_all.remove(m_rows[i].id);
			}
		}
		m_rows.resize(nextTotal);
		m_pagedTotal = nextTotal;
		if(m_pageSize > 0)
		{
			const int totalPages = (m_pagedTotal + m_pageSize - 1) / m_pageSize;
			m_requestedPages.removeIf([totalPages](int p) { return p >= totalPages; });
		}
		endRemoveRows();
		emit countChanged();
	}
	for(const proto::SessionInfo& info : sessions)
	{
		m_all.insert(info.id, info);
	}
	for(qsizetype i = 0; i < sessions.size(); ++i)
	{
		const int slot = offset + int(i);
		if(slot >= m_rows.size())
		{
			break;
		}
		m_rows[slot] = toRow(sessions.at(i));
	}
	m_requestedPages.insert(page);
	updatePagedRootColors();
	if(!sessions.isEmpty() && offset < m_rows.size())
	{
		const int lastSlot = std::min(int(m_rows.size()) - 1, offset + int(sessions.size()) - 1);
		emit dataChanged(index(offset), index(lastSlot));
	}
	updatePinnedCount();
}

void SessionListModel::refreshPaged(const QList<proto::SessionInfo>& firstPage, int total)
{
	if(!m_paged)
	{
		resetPaged(total, m_pageSize);
		setPage(0, firstPage, total);
		return;
	}
	const int oldCount = count();
	const int nextTotal = std::max(std::max(0, total), int(firstPage.size()));
	m_all.clear();
	m_requestedPages.clear();
	if(nextTotal > 0)
	{
		m_requestedPages.insert(0);
	}
	QList<Row> wanted;
	wanted.reserve(firstPage.size());
	QSet<QString> keepIds;
	keepIds.reserve(firstPage.size());
	for(const proto::SessionInfo& info : firstPage)
	{
		m_all.insert(info.id, info);
		keepIds.insert(info.id);
		wanted.append(toRow(info));
	}

	// Remove non-surviving runs in batches from back to front so surviving page-0 delegates
	// (e.g. a HistoryRow whose ContextMenu is closing) stay alive across filter refreshes.
	QSet<QString> keptSeen;
	keptSeen.reserve(firstPage.size());
	qsizetype runEnd = -1;
	const auto flushRun = [this, &runEnd](qsizetype runStart) {
		if(runEnd < runStart)
		{
			return;
		}
		beginRemoveRows({}, int(runStart), int(runEnd));
		m_rows.remove(runStart, runEnd - runStart + 1);
		endRemoveRows();
		runEnd = -1;
	};
	for(qsizetype i = m_rows.size() - 1; i >= 0; --i)
	{
		const Row& row = m_rows.at(i);
		const bool keep = row.loaded && keepIds.contains(row.id) && !keptSeen.contains(row.id);
		if(keep)
		{
			flushRun(i + 1);
			keptSeen.insert(row.id);
		}
		else if(runEnd < 0)
		{
			runEnd = i;
		}
	}
	flushRun(0);

	for(qsizetype i = 0; i < wanted.size(); ++i)
	{
		placeRow(i, wanted.at(i));
	}
	if(nextTotal > int(m_rows.size()))
	{
		beginInsertRows({}, int(m_rows.size()), nextTotal - 1);
		m_rows.resize(nextTotal);
		endInsertRows();
	}
	m_pagedTotal = int(m_rows.size());
	updatePagedRootColors();
	updatePinnedCount();
	if(count() != oldCount)
	{
		emit countChanged();
	}
}

bool SessionListModel::updatePagedSession(const proto::SessionInfo& info)
{
	if(!m_paged || info.id.isEmpty())
	{
		return false;
	}
	const int pos = indexOf(info.id);
	if(pos < 0)
	{
		return false;
	}
	m_all.insert(info.id, info);
	Row next = toRow(info);
	if(!next.rootId.isEmpty())
	{
		next.rootColorIndex = m_allRootColorIndices.value(next.rootId, -1);
	}
	if(m_rows[pos] != next)
	{
		m_rows[pos] = std::move(next);
		emit dataChanged(index(pos), index(pos));
	}
	updatePagedRootColors();
	updatePinnedCount();
	return true;
}

bool SessionListModel::removePagedSession(const QString& sessionId)
{
	if(!m_paged || sessionId.isEmpty())
	{
		return false;
	}
	const int pos = indexOf(sessionId);
	if(pos < 0)
	{
		return false;
	}
	QList<int> invalidatedPages;
	beginRemoveRows({}, pos, pos);
	m_all.remove(sessionId);
	m_rows.removeAt(pos);
	m_pagedTotal = int(m_rows.size());
	if(m_pageSize > 0)
	{
		const int startPage = pos / m_pageSize;
		const int totalPages = (m_pagedTotal + m_pageSize - 1) / m_pageSize;
		for(int page = startPage; page < totalPages; ++page)
		{
			const int pageStart = page * m_pageSize;
			const int pageEnd = std::min(m_pagedTotal, pageStart + m_pageSize);
			const bool hasUnloaded = std::any_of(
				m_rows.cbegin() + pageStart,
				m_rows.cbegin() + pageEnd,
				[](const Row& r) { return !r.loaded; });
			if(hasUnloaded)
			{
				m_requestedPages.remove(page);
				invalidatedPages.append(page);
			}
		}
		for(auto it = m_requestedPages.begin(); it != m_requestedPages.end();)
		{
			if(*it >= totalPages)
			{
				invalidatedPages.append(*it);
				it = m_requestedPages.erase(it);
			}
			else
			{
				++it;
			}
		}
	}
	endRemoveRows();
	for(const int page : std::as_const(invalidatedPages))
	{
		emit pageInvalidated(page);
	}
	emit countChanged();
	updatePinnedCount();
	return true;
}

void SessionListModel::clearRequestedPage(int page)
{
	m_requestedPages.remove(page);
}

void SessionListModel::setFilter(const QString& filter)
{
	if(filter == m_filter)
	{
		return;
	}
	m_filter = filter;
	if(!m_paged)
	{
		rebuild();
	}
	emit filterChanged();
}

void SessionListModel::setCreatorFilter(CreatorFilter filter)
{
	if(filter == m_creatorFilter)
	{
		return;
	}
	m_creatorFilter = filter;
	if(!m_paged)
	{
		rebuild();
	}
	emit creatorFilterChanged();
}

void SessionListModel::setCreatorId(const QString& id)
{
	if(id == m_creatorId)
	{
		return;
	}
	m_creatorId = id;
	if(!m_paged && m_creatorFilter == CreatorFilter::ByCreator)
	{
		rebuild();
	}
	emit creatorIdChanged();
}

void SessionListModel::setCwdFilter(const QString& cwd)
{
	if(cwd == m_cwdFilter)
	{
		return;
	}
	m_cwdFilter = cwd;
	if(!m_paged)
	{
		rebuild();
	}
	emit cwdFilterChanged();
}

void SessionListModel::setFilters(const QString& cwd, CreatorFilter creatorFilter, const QString& creatorId)
{
	const bool cwdUpdated = cwd != m_cwdFilter;
	const bool creatorFilterUpdated = creatorFilter != m_creatorFilter;
	const bool creatorIdUpdated = creatorId != m_creatorId;
	if(!cwdUpdated && !creatorFilterUpdated && !creatorIdUpdated)
	{
		return;
	}
	m_cwdFilter = cwd;
	m_creatorFilter = creatorFilter;
	m_creatorId = creatorId;
	if(!m_paged && (cwdUpdated || creatorFilterUpdated || (m_creatorFilter == CreatorFilter::ByCreator && creatorIdUpdated)))
	{
		rebuild();
	}
	if(cwdUpdated)
	{
		emit cwdFilterChanged();
	}
	if(creatorFilterUpdated)
	{
		emit creatorFilterChanged();
	}
	if(creatorIdUpdated)
	{
		emit creatorIdChanged();
	}
}

void SessionListModel::setKnownSessions(const QList<proto::SessionInfo>& sessions)
{
	m_known.clear();
	for(const proto::SessionInfo& info : sessions)
	{
		m_known.insert(info.id, info);
	}
	if(m_paged)
	{
		refreshPagedKnown();
		return;
	}
	rebuild();
}

QString SessionListModel::displayName(const QString& sessionId) const
{
	const proto::SessionInfo* info = findKnown(sessionId);
	return info != nullptr ? displayTitle(info->id, info->title, info->name, info->cwd) : sessionId;
}

QString SessionListModel::displayTitleFor(const proto::SessionInfo& info)
{
	return displayTitle(info.id, info.title, info.name, info.cwd);
}
void SessionListModel::setCurrentId(const QString& id)
{
	if(id == m_currentId)
	{
		return;
	}
	const QString old = m_currentId;
	m_currentId = id;
	emitRowChanged(old);
	emitRowChanged(id);
}

void SessionListModel::setTileIds(const QStringList& ids)
{
	if(ids == m_tileIds)
	{
		return;
	}
	const QStringList old = m_tileIds;
	m_tileIds = ids;
	for(const QString& id : old + ids)
	{
		emitRowChanged(id);
	}
}

void SessionListModel::setLiveOrder(const QStringList& ids)
{
	QHash<QString, int> next;
	int rank = 0;
	for(const QString& id : ids)
	{
		if(!id.isEmpty() && !next.contains(id))
		{
			next.insert(id, rank++);
		}
	}
	if(next == m_liveOrder)
	{
		return;
	}
	m_liveOrder = std::move(next);
	if(!m_paged)
	{
		rebuild();
	}
}

void SessionListModel::emitRowChanged(const QString& id)
{
	const int row = indexOf(id);
	if(row >= 0)
	{
		emit dataChanged(index(row), index(row), {IsCurrentRole, IsTileRole});
	}
}

int SessionListModel::indexOf(const QString& sessionId) const
{
	if(sessionId.isEmpty())
	{
		return -1;
	}
	for(qsizetype i = 0; i < m_rows.size(); ++i)
	{
		if(m_rows[i].loaded && m_rows[i].id == sessionId)
		{
			return int(i);
		}
	}
	return -1;
}

bool SessionListModel::isLiveAt(int row) const
{
	return row >= 0 && row < m_rows.size() && m_rows[row].loaded && m_rows[row].live;
}
bool SessionListModel::isPinnedAt(int row) const
{
	return row >= 0 && row < m_rows.size() && m_rows[row].loaded && m_rows[row].pinned;
}

const proto::SessionInfo* SessionListModel::find(const QString& sessionId) const
{
	const auto it = m_all.constFind(sessionId);
	return it == m_all.constEnd() ? nullptr : &*it;
}

const proto::SessionInfo* SessionListModel::findKnown(const QString& sessionId) const
{
	if(const proto::SessionInfo* direct = find(sessionId))
	{
		return direct;
	}
	const auto it = m_known.constFind(sessionId);
	return it == m_known.constEnd() ? nullptr : &*it;
}

void SessionListModel::removeGone(const QList<Row>& wanted)
{
	QSet<QString> keep;
	for(const Row& row : wanted)
	{
		keep.insert(row.id);
	}
	for(qsizetype i = m_rows.size() - 1; i >= 0; --i)
	{
		if(keep.contains(m_rows[i].id))
		{
			continue;
		}
		beginRemoveRows({}, int(i), int(i));
		m_rows.removeAt(i);
		endRemoveRows();
	}
}

// The row at or after `start` with `sessionId`, or -1.
qsizetype SessionListModel::findRowFrom(qsizetype start, const QString& sessionId) const
{
	for(qsizetype j = start; j < m_rows.size(); ++j)
	{
		if(m_rows[j].id == sessionId)
		{
			return j;
		}
	}
	return -1;
}

// Makes row `i` show `wanted`: moves it up from further down, inserts it, or updates it.
void SessionListModel::placeRow(qsizetype i, const Row& wanted)
{
	if(i >= m_rows.size())
	{
		beginInsertRows({}, int(i), int(i));
		m_rows.append(wanted);
		endInsertRows();
		return;
	}
	if(m_rows[i].id != wanted.id)
	{
		const qsizetype from = findRowFrom(i + 1, wanted.id);
		if(from < 0)
		{
			beginInsertRows({}, int(i), int(i));
			m_rows.insert(i, wanted);
			endInsertRows();
			return;
		}
		beginMoveRows({}, int(from), int(from), {}, int(i));
		m_rows.move(from, i);
		endMoveRows();
	}
	if(m_rows[i] != wanted)
	{
		m_rows[i] = wanted;
		emit dataChanged(index(int(i)), index(int(i)));
	}
}

// Brings m_rows to the wanted list with the fewest row operations: removes what is gone,
// then goes through the wanted rows in order and moves, inserts or updates each one.
void SessionListModel::rebuild()
{
	QList<Row> allRows;
	allRows.reserve(m_all.size());
	QSet<QString> liveRootIds;
	QSet<QString> allRootIds;
	for(const proto::SessionInfo& info : std::as_const(m_all))
	{
		Row row = toRow(info);
		if(!row.rootId.isEmpty())
		{
			allRootIds.insert(row.rootId);
			if(row.live)
			{
				liveRootIds.insert(row.rootId);
			}
		}
		allRows.append(std::move(row));
	}
	m_liveRootColorIndices = assignRootColorIndices(liveRootIds);
	m_allRootColorIndices = allRootIds.size() == liveRootIds.size() ? m_liveRootColorIndices : assignRootColorIndices(allRootIds);

	QList<Row> wanted;
	wanted.reserve(allRows.size());
	for(Row& row : allRows)
	{
		if(!row.rootId.isEmpty())
		{
			row.rootColorIndex = (row.live ? m_liveRootColorIndices : m_allRootColorIndices).value(row.rootId, -1);
		}
		if(matchesFilter(row))
		{
			wanted.append(std::move(row));
		}
	}
	std::ranges::sort(wanted, [this](const Row& a, const Row& b) { return before(a, b); });

	const int oldCount = count();
	const int oldPinnedCount = m_pinnedCount;
	removeGone(wanted);
	for(qsizetype i = 0; i < wanted.size(); ++i)
	{
		placeRow(i, wanted[i]);
	}
	m_pinnedCount = static_cast<int>(std::ranges::count_if(m_rows, [](const Row& row) { return row.loaded && row.pinned; }));
	if(count() != oldCount)
	{
		emit countChanged();
	}
	if(m_pinnedCount != oldPinnedCount)
	{
		emit pinnedCountChanged();
	}
}

void SessionListModel::updatePinnedCount()
{
	const int oldPinnedCount = m_pinnedCount;
	m_pinnedCount = static_cast<int>(std::ranges::count_if(m_rows, [](const Row& row) { return row.loaded && row.pinned; }));
	if(m_pinnedCount != oldPinnedCount)
	{
		emit pinnedCountChanged();
	}
}

void SessionListModel::updatePagedRootColors()
{
	QSet<QString> rootIds;
	for(const Row& row : std::as_const(m_rows))
	{
		if(row.loaded && !row.rootId.isEmpty())
		{
			rootIds.insert(row.rootId);
		}
	}
	m_allRootColorIndices = assignRootColorIndices(rootIds);
	for(qsizetype i = 0; i < m_rows.size(); ++i)
	{
		if(!m_rows[i].loaded || m_rows[i].rootId.isEmpty())
		{
			continue;
		}
		const int colorIdx = m_allRootColorIndices.value(m_rows[i].rootId, -1);
		if(m_rows[i].rootColorIndex != colorIdx)
		{
			m_rows[i].rootColorIndex = colorIdx;
			emit dataChanged(index(int(i)), index(int(i)), {RootColorIndexRole});
		}
	}
}

void SessionListModel::refreshPagedKnown()
{
	for(qsizetype i = 0; i < m_rows.size(); ++i)
	{
		if(!m_rows[i].loaded)
		{
			continue;
		}
		const auto it = m_all.constFind(m_rows[i].id);
		if(it == m_all.constEnd())
		{
			continue;
		}
		Row updated = toRow(*it);
		updated.rootColorIndex = m_rows[i].rootColorIndex;
		if(m_rows[i] != updated)
		{
			m_rows[i] = std::move(updated);
			emit dataChanged(index(int(i)), index(int(i)));
		}
	}
	updatePagedRootColors();
}
int SessionListModel::rowCount(const QModelIndex& parent) const
{
	return parent.isValid() ? 0 : int(m_rows.size());
}

QVariant SessionListModel::data(const QModelIndex& index, int role) const
{
	if(!index.isValid() || index.row() < 0 || index.row() >= m_rows.size())
	{
		return {};
	}
	const Row& row = m_rows[index.row()];
	if(m_paged && !row.loaded && m_pageSize > 0)
	{
		const int page = index.row() / m_pageSize;
		if(!m_requestedPages.contains(page))
		{
			m_requestedPages.insert(page);
			auto* self = const_cast<SessionListModel*>(this);
			QMetaObject::invokeMethod(self, [self, page] { emit self->pageNeeded(page); }, Qt::QueuedConnection);
		}
	}
	return roleData(row, role);
}

QVariantMap SessionListModel::get(const QString& sessionId) const
{
	const proto::SessionInfo* info = find(sessionId);
	if(info == nullptr)
	{
		return {};
	}
	Row row = toRow(*info);
	if(!row.rootId.isEmpty())
	{
		row.rootColorIndex = (row.live ? m_liveRootColorIndices : m_allRootColorIndices).value(row.rootId, -1);
	}
	QVariantMap map;
	const QHash<int, QByteArray> names = roleNames();
	for(auto it = names.cbegin(); it != names.cend(); ++it)
	{
		map.insert(QString::fromLatin1(it.value()), roleData(row, it.key()));
	}
	return map;
}

QVariantMap SessionListModel::rowAt(int row) const
{
	if(row < 0 || row >= m_rows.size())
	{
		return {};
	}
	const Row& item = m_rows[row];
	QVariantMap map;
	const QHash<int, QByteArray> names = roleNames();
	for(auto it = names.cbegin(); it != names.cend(); ++it)
	{
		map.insert(QString::fromLatin1(it.value()), roleData(item, it.key()));
	}
	return map;
}
QVariant SessionListModel::roleData(const Row& row, int role) const
{
	switch(role)
	{
	case SessionIdRole:
		return row.id;
	case NameRole:
		return row.name;
	case TitleRole:
		return row.title;
	case DisplayTitleRole:
		return row.loaded ? displayTitle(row.id, row.title, row.name, row.cwd) : QString();
	case CwdRole:
		return row.cwd;
	case DirNameRole:
		return row.loaded ? lastComponent(row.cwd) : QString();
	case AgentRole:
		return row.agent;
	case ProviderRole:
		return row.provider;
	case ModelIdRole:
		return row.modelId;
	case VariantRole:
		return row.variant;
	case ModelLabelRole:
		return row.modelLabel;
	case StateRole:
		return row.loaded ? stateName(row.state) : QString();
	case BusySinceRole:
		return row.busySince;
	case UpdatedAtRole:
		return row.updatedAt;
	case CreatedAtRole:
		return row.createdAt;
	case TodoDoneRole:
		return row.todoDone;
	case TodoTotalRole:
		return row.todoTotal;
	case TodoAllDoneRole:
		return row.todoTotal > 0 && row.todoDone == row.todoTotal;
	case HasPermissionRole:
		return row.state == State::WaitingPermission || row.state == State::WaitingQuestion;
	case LastErrorRole:
		return row.lastError;
	case HasErrorRole:
		return !row.lastError.isEmpty();
	case AttachedRole:
		return row.attached;
	case IsCurrentRole:
		return row.loaded && !row.id.isEmpty() && row.id == m_currentId;
	case IsTileRole:
		return row.loaded && !row.id.isEmpty() && m_tileIds.contains(row.id);
	case IsLiveRole:
		return row.live;
	case ParentIdRole:
		return row.parentId;
	case CreatorNameRole:
		return row.creatorName;
	case RootIdRole:
		return row.rootId;
	case RootNameRole:
		return row.rootName;
	case RootColorIndexRole:
		return row.rootColorIndex;
	case PinnedRole:
		return row.pinned;
	case PinnedAtRole:
		return row.pinnedAt;
	case IsLoadedRole:
		return row.loaded;
	default:
		return {};
	}
}

QHash<int, QByteArray> SessionListModel::roleNames() const
{
	return {
		{SessionIdRole, "sessionId"},
		{NameRole, "name"},
		{TitleRole, "title"},
		{DisplayTitleRole, "displayTitle"},
		{CwdRole, "cwd"},
		{DirNameRole, "dirName"},
		{AgentRole, "agent"},
		{ProviderRole, "provider"},
		{ModelIdRole, "modelId"},
		{VariantRole, "variant"},
		{ModelLabelRole, "modelLabel"},
		{StateRole, "activity"},
		{BusySinceRole, "busySince"},
		{UpdatedAtRole, "updatedAt"},
		{CreatedAtRole, "createdAt"},
		{TodoDoneRole, "todoDone"},
		{TodoTotalRole, "todoTotal"},
		{TodoAllDoneRole, "todoAllDone"},
		{HasPermissionRole, "hasPermission"},
		{LastErrorRole, "lastError"},
		{HasErrorRole, "hasError"},
		{AttachedRole, "attached"},
		{IsCurrentRole, "isCurrent"},
		{IsTileRole, "isTile"},
		{IsLiveRole, "isLive"},
		{ParentIdRole, "parentId"},
		{CreatorNameRole, "creatorName"},
		{RootIdRole, "rootId"},
		{RootNameRole, "rootName"},
		{RootColorIndexRole, "rootColorIndex"},
		{PinnedRole, "pinned"},
		{PinnedAtRole, "pinnedAt"},
		{IsLoadedRole, "isLoaded"},
	};
}

} // namespace refgui::workspace
