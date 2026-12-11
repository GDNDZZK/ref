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
	row.closedAt = info.closedAt.value_or(0);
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
	const qint64 left = a.live ? a.createdAt : (a.closedAt > 0 ? a.closedAt : a.updatedAt);
	const qint64 right = b.live ? b.createdAt : (b.closedAt > 0 ? b.closedAt : b.updatedAt);
	if(left != right)
	{
		return left > right;
	}
	return a.live ? (a.id < b.id) : (a.id > b.id);
}

void SessionListModel::setSessions(const QList<proto::SessionInfo>& sessions)
{
	if(m_paged)
	{
		const int oldCount = count();
		const int oldPinnedCount = m_pinnedCount;
		beginResetModel();
		m_paged = false;
		m_pagedTotal = 0;
		m_pagedPages.clear();
		m_pageLru.clear();
		m_requestedPages.clear();
		m_all.clear();
		for(const proto::SessionInfo& info : sessions)
		{
			m_all.insert(info.id, info);
		}
		m_rows = buildWantedRows();
		m_pinnedCount = static_cast<int>(std::ranges::count_if(m_rows, [](const Row& row) { return row.loaded && row.pinned; }));
		endResetModel();
		if(count() != oldCount)
		{
			emit countChanged();
		}
		if(m_pinnedCount != oldPinnedCount)
		{
			emit pinnedCountChanged();
		}
		return;
	}
	m_all.clear();
	for(const proto::SessionInfo& info : sessions)
	{
		m_all.insert(info.id, info);
	}
	rebuild();
}

void SessionListModel::resetPaged(int total, int pageSize, int maxCachedPages)
{
	const int oldCount = count();
	const int oldPinnedCount = m_pinnedCount;
	beginResetModel();
	m_paged = true;
	m_pageSize = std::max(1, pageSize);
	if(maxCachedPages > 0)
	{
		m_maxCachedPages = std::max(MinCachedPages, maxCachedPages);
	}
	m_pagedTotal = std::max(0, total);
	m_all.clear();
	m_rows.clear();
	m_pagedPages.clear();
	m_pageLru.clear();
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

void SessionListModel::setMaxCachedPages(int maxPages)
{
	const int clamped = std::max(MinCachedPages, maxPages);
	if(clamped == m_maxCachedPages)
	{
		return;
	}
	m_maxCachedPages = clamped;
	if(!m_paged)
	{
		return;
	}
	QList<std::pair<int, int>> evictedRanges;
	evictExcessPages(-1, evictedRanges);
	if(evictedRanges.isEmpty())
	{
		return;
	}
	updatePagedRootColors();
	for(const auto& [evictedPage, oldSize] : std::as_const(evictedRanges))
	{
		const int pageStart = evictedPage * m_pageSize;
		const int pageEnd = std::min(m_pagedTotal - 1, pageStart + oldSize - 1);
		if(pageStart >= 0 && pageStart <= pageEnd)
		{
			emit dataChanged(index(pageStart), index(pageEnd));
		}
	}
	updatePinnedCount();
	for(const auto& [evictedPage, oldSize] : std::as_const(evictedRanges))
	{
		Q_UNUSED(oldSize)
		emit pageInvalidated(evictedPage);
	}
}

QList<proto::SessionInfo> SessionListModel::cachedPagedSessions() const
{
	if(!m_paged)
	{
		return {};
	}
	return m_all.values();
}

const SessionListModel::Row& SessionListModel::rowAtSlot(int row) const
{
	static const Row emptyRow;
	if(row < 0)
	{
		return emptyRow;
	}
	if(!m_paged)
	{
		return row < m_rows.size() ? m_rows.at(row) : emptyRow;
	}
	if(row >= m_pagedTotal || m_pageSize <= 0)
	{
		return emptyRow;
	}
	const int page = row / m_pageSize;
	const int slot = row % m_pageSize;
	const auto it = m_pagedPages.constFind(page);
	if(it == m_pagedPages.constEnd() || slot >= it->size())
	{
		return emptyRow;
	}
	return it->at(slot);
}

void SessionListModel::touchPageLru(int page) const
{
	if(m_pageLru.isEmpty() || m_pageLru.back() != page)
	{
		m_pageLru.removeOne(page);
		m_pageLru.append(page);
	}
}

void SessionListModel::removeUnusedFromAll(const QList<Row>& removedRows)
{
	if(removedRows.isEmpty() || m_all.isEmpty())
	{
		return;
	}
	QSet<QString> stillCached;
	for(auto it = m_pagedPages.cbegin(); it != m_pagedPages.cend(); ++it)
	{
		for(const Row& row : it.value())
		{
			if(row.loaded && !row.id.isEmpty())
			{
				stillCached.insert(row.id);
			}
		}
	}
	for(const Row& row : removedRows)
	{
		if(row.loaded && !row.id.isEmpty() && !stillCached.contains(row.id))
		{
			m_all.remove(row.id);
		}
	}
}

void SessionListModel::evictExcessPages(int keepPage, QList<std::pair<int, int>>& evictedRanges)
{
	while(m_pagedPages.size() > m_maxCachedPages && !m_pageLru.isEmpty())
	{
		int victim = -1;
		for(int i = 0; i < m_pageLru.size(); ++i)
		{
			if(m_pageLru.at(i) != keepPage)
			{
				victim = m_pageLru.takeAt(i);
				break;
			}
		}
		if(victim < 0)
		{
			break;
		}
		const QList<Row> evictedRows = m_pagedPages.take(victim);
		m_requestedPages.remove(victim);
		removeUnusedFromAll(evictedRows);
		evictedRanges.append({victim, int(evictedRows.size())});
	}
}

void SessionListModel::setPage(int page, const QList<proto::SessionInfo>& sessions, int total)
{
	if(!m_paged || page < 0 || m_pageSize <= 0)
	{
		return;
	}
	const int offset = page * m_pageSize;
	const int pageCount = std::min(int(sessions.size()), m_pageSize);
	const int filledEnd = pageCount == 0 ? 0 : offset + pageCount;
	const int nextTotal = total >= 0 ? std::max(total, filledEnd) : std::max(m_pagedTotal, filledEnd);
	QList<int> truncatedInvalidated;
	if(nextTotal > m_pagedTotal)
	{
		beginInsertRows({}, m_pagedTotal, nextTotal - 1);
		m_pagedTotal = nextTotal;
		endInsertRows();
		emit countChanged();
	}
	else if(nextTotal < m_pagedTotal)
	{
		beginRemoveRows({}, nextTotal, m_pagedTotal - 1);
		m_pagedTotal = nextTotal;
		QList<Row> droppedRows;
		for(auto it = m_pagedPages.begin(); it != m_pagedPages.end();)
		{
			const int p = it.key();
			const int pStart = p * m_pageSize;
			if(pStart >= m_pagedTotal)
			{
				droppedRows.append(it.value());
				m_pageLru.removeOne(p);
				m_requestedPages.remove(p);
				truncatedInvalidated.append(p);
				it = m_pagedPages.erase(it);
			}
			else if(pStart + int(it->size()) > m_pagedTotal)
			{
				const int keepLen = m_pagedTotal - pStart;
				for(int i = keepLen; i < it->size(); ++i)
				{
					droppedRows.append(it->at(i));
				}
				it->resize(keepLen);
				++it;
			}
			else
			{
				++it;
			}
		}
		const int totalPages = (m_pagedTotal + m_pageSize - 1) / m_pageSize;
		m_requestedPages.removeIf([totalPages](int p) { return p >= totalPages; });
		removeUnusedFromAll(droppedRows);
		endRemoveRows();
		emit countChanged();
	}
	for(int i = 0; i < pageCount; ++i)
	{
		m_all.insert(sessions.at(i).id, sessions.at(i));
	}
	QList<Row> rows;
	rows.reserve(pageCount);
	for(int i = 0; i < pageCount; ++i)
	{
		rows.append(toRow(sessions.at(i)));
	}
	const QList<Row> oldPageRows = m_pagedPages.take(page);
	if(!rows.isEmpty() && offset < m_pagedTotal)
	{
		m_pagedPages.insert(page, rows);
		touchPageLru(page);
		m_requestedPages.insert(page);
	}
	else
	{
		m_pageLru.removeOne(page);
	}
	removeUnusedFromAll(oldPageRows);
	QList<std::pair<int, int>> evictedRanges;
	evictExcessPages(page, evictedRanges);
	updatePagedRootColors();
	if(!rows.isEmpty() && offset < m_pagedTotal)
	{
		const int lastSlot = std::min(m_pagedTotal - 1, offset + int(rows.size()) - 1);
		emit dataChanged(index(offset), index(lastSlot));
	}
	for(const auto& [evictedPage, oldSize] : std::as_const(evictedRanges))
	{
		const int pageStart = evictedPage * m_pageSize;
		const int pageEnd = std::min(m_pagedTotal - 1, pageStart + oldSize - 1);
		if(pageStart >= 0 && pageStart <= pageEnd)
		{
			emit dataChanged(index(pageStart), index(pageEnd));
		}
	}
	updatePinnedCount();
	std::ranges::sort(truncatedInvalidated);
	for(const int p : std::as_const(truncatedInvalidated))
	{
		emit pageInvalidated(p);
	}
	for(const auto& [evictedPage, oldSize] : std::as_const(evictedRanges))
	{
		Q_UNUSED(oldSize)
		emit pageInvalidated(evictedPage);
	}
}

bool SessionListModel::refreshPaged(const QList<proto::SessionInfo>& firstPage, int total)
{
	if(!m_paged)
	{
		resetPaged(total, m_pageSize);
		setPage(0, firstPage, total);
		return true;
	}
	const int page0Count = std::min(int(firstPage.size()), m_pageSize);
	const int nextTotal = std::max(std::max(0, total), page0Count);
	if(m_pagedTotal == 0 && nextTotal == 0 && page0Count == 0)
	{
		return false;
	}

	auto page0It = m_pagedPages.find(0);
	const bool sameStructure = page0It != m_pagedPages.end()
		&& nextTotal == m_pagedTotal
		&& page0It->size() == page0Count
		&& [&] {
			for(int i = 0; i < page0Count; ++i)
			{
				if(page0It->at(i).id != firstPage.at(i).id)
				{
					return false;
				}
			}
			return true;
		}();

	if(sameStructure)
	{
		for(int i = 0; i < page0Count; ++i)
		{
			m_all.insert(firstPage.at(i).id, firstPage.at(i));
		}
		touchPageLru(0);
		if(nextTotal > 0)
		{
			m_requestedPages.insert(0);
		}
		for(int i = 0; i < page0Count; ++i)
		{
			Row next = toRow(firstPage.at(i));
			if(!next.rootId.isEmpty())
			{
				next.rootColorIndex = m_allRootColorIndices.value(next.rootId, -1);
			}
			if(page0It->at(i) != next)
			{
				(*page0It)[i] = std::move(next);
				emit dataChanged(index(i), index(i));
			}
		}
		updatePagedRootColors();
		updatePinnedCount();
		return false;
	}

	QList<std::pair<int, int>> clearedLaterPages;
	QList<int> laterKeys;
	for(auto it = m_pagedPages.cbegin(); it != m_pagedPages.cend(); ++it)
	{
		if(it.key() > 0)
		{
			laterKeys.append(it.key());
		}
	}
	std::ranges::sort(laterKeys);
	for(const int p : std::as_const(laterKeys))
	{
		const QList<Row> removed = m_pagedPages.take(p);
		m_pageLru.removeOne(p);
		clearedLaterPages.append({p, int(removed.size())});
	}
	m_requestedPages.removeIf([](int p) { return p > 0; });

	m_all.clear();
	for(int i = 0; i < page0Count; ++i)
	{
		m_all.insert(firstPage.at(i).id, firstPage.at(i));
	}
	QList<Row> wanted;
	wanted.reserve(page0Count);
	for(int i = 0; i < page0Count; ++i)
	{
		Row row = toRow(firstPage.at(i));
		if(!row.rootId.isEmpty())
		{
			row.rootColorIndex = m_allRootColorIndices.value(row.rootId, -1);
		}
		wanted.append(std::move(row));
	}

	const int oldCount = m_pagedTotal;
	if(nextTotal > m_pagedTotal)
	{
		beginInsertRows({}, m_pagedTotal, nextTotal - 1);
		m_pagedTotal = nextTotal;
		endInsertRows();
	}

	int clearedPage0Size = 0;
	if(page0Count == 0)
	{
		const QList<Row> removedPage0 = m_pagedPages.take(0);
		clearedPage0Size = int(removedPage0.size());
		m_pageLru.removeOne(0);
		m_requestedPages.remove(0);
	}
	{
		if(!m_pagedPages.contains(0))
		{
			m_pagedPages.insert(0, wanted);
			emit dataChanged(index(0), index(page0Count - 1));
		}
		else
		{
			QList<Row>& page0 = m_pagedPages[0];
			const int oldP0 = int(page0.size());
			if(oldP0 < page0Count)
			{
				page0.resize(page0Count);
			}
			for(int i = 0; i < page0Count; ++i)
			{
				const QString& targetId = wanted.at(i).id;
				if(page0.at(i).id != targetId)
				{
					int found = -1;
					for(int j = i + 1; j < page0.size(); ++j)
					{
						if(page0.at(j).loaded && page0.at(j).id == targetId)
						{
							found = j;
							break;
						}
					}
					if(found >= 0)
					{
						beginMoveRows({}, found, found, {}, i);
						page0.move(found, i);
						endMoveRows();
					}
					else
					{
						bool currentNeededLater = false;
						if(page0.at(i).loaded)
						{
							for(int w = i + 1; w < page0Count; ++w)
							{
								if(wanted.at(w).id == page0.at(i).id)
								{
									currentNeededLater = true;
									break;
								}
							}
						}
						if(currentNeededLater)
						{
							int swapIdx = -1;
							for(int k = i + 1; k < page0.size(); ++k)
							{
								bool neededLater = false;
								if(page0.at(k).loaded)
								{
									for(int w = i + 1; w < page0Count; ++w)
									{
										if(wanted.at(w).id == page0.at(k).id)
										{
											neededLater = true;
											break;
										}
									}
								}
								if(!neededLater)
								{
									swapIdx = k;
									break;
								}
							}
							if(swapIdx >= 0)
							{
								beginMoveRows({}, swapIdx, swapIdx, {}, i);
								page0.move(swapIdx, i);
								endMoveRows();
							}
						}
					}
				}
				if(page0.at(i) != wanted.at(i))
				{
					page0[i] = wanted.at(i);
					emit dataChanged(index(i), index(i));
				}
			}
			const int currentSize = int(page0.size());
			page0.resize(page0Count);
			if(currentSize > page0Count && page0Count < nextTotal)
			{
				const int tailEnd = std::min(nextTotal - 1, currentSize - 1);
				if(page0Count <= tailEnd)
				{
					emit dataChanged(index(page0Count), index(tailEnd));
				}
			}
		}
		touchPageLru(0);
		m_requestedPages.insert(0);
	}

	if(nextTotal < m_pagedTotal)
	{
		beginRemoveRows({}, nextTotal, m_pagedTotal - 1);
		m_pagedTotal = nextTotal;
		endRemoveRows();
	}

	if(clearedPage0Size > 0 && m_pagedTotal > 0)
	{
		const int page0End = std::min(m_pagedTotal - 1, clearedPage0Size - 1);
		if(page0End >= 0)
		{
			emit dataChanged(index(0), index(page0End));
		}
	}
	for(const auto& [clearedPage, oldSize] : std::as_const(clearedLaterPages))
	{
		const int pageStart = clearedPage * m_pageSize;
		const int pageEnd = std::min(m_pagedTotal - 1, pageStart + oldSize - 1);
		if(pageStart >= 0 && pageStart <= pageEnd)
		{
			emit dataChanged(index(pageStart), index(pageEnd));
		}
	}

	updatePagedRootColors();
	updatePinnedCount();
	if(m_pagedTotal != oldCount)
	{
		emit countChanged();
	}
	if(clearedPage0Size > 0 && m_pagedTotal > 0)
	{
		emit pageInvalidated(0);
	}
	for(const auto& [clearedPage, oldSize] : std::as_const(clearedLaterPages))
	{
		Q_UNUSED(oldSize)
		emit pageInvalidated(clearedPage);
	}
	return true;
}

bool SessionListModel::matchesSession(const proto::SessionInfo& info) const
{
	return matchesFilter(toRow(info));
}

int SessionListModel::contiguousCachedPageCount() const
{
	int count = 0;
	while(m_pagedPages.contains(count))
	{
		++count;
	}
	return count;
}

void SessionListModel::setPagedTotal(int total)
{
	if(!m_paged || m_pageSize <= 0)
	{
		return;
	}
	const int nextTotal = std::max(0, total);
	if(nextTotal == m_pagedTotal)
	{
		return;
	}
	if(nextTotal > m_pagedTotal)
	{
		const int oldTotal = m_pagedTotal;
		int invalidatedOldLastPage = -1;
		int oldLastPageLen = 0;
		beginInsertRows({}, oldTotal, nextTotal - 1);
		m_pagedTotal = nextTotal;
		if(oldTotal > 0 && (oldTotal % m_pageSize) != 0)
		{
			const int oldLastPage = (oldTotal - 1) / m_pageSize;
			if(m_pagedPages.contains(oldLastPage))
			{
				const QList<Row> removed = m_pagedPages.take(oldLastPage);
				oldLastPageLen = int(removed.size());
				m_pageLru.removeOne(oldLastPage);
				m_requestedPages.remove(oldLastPage);
				removeUnusedFromAll(removed);
				invalidatedOldLastPage = oldLastPage;
			}
			else if(m_requestedPages.remove(oldLastPage))
			{
				invalidatedOldLastPage = oldLastPage;
			}
		}
		endInsertRows();
		if(invalidatedOldLastPage >= 0)
		{
			if(oldLastPageLen > 0)
			{
				const int pageStart = invalidatedOldLastPage * m_pageSize;
				const int pageEnd = std::min(m_pagedTotal - 1, pageStart + oldLastPageLen - 1);
				if(pageStart >= 0 && pageStart <= pageEnd)
				{
					emit dataChanged(index(pageStart), index(pageEnd));
				}
			}
			updatePagedRootColors();
			updatePinnedCount();
			emit pageInvalidated(invalidatedOldLastPage);
		}
		emit countChanged();
		return;
	}
	QList<int> truncatedInvalidated;
	beginRemoveRows({}, nextTotal, m_pagedTotal - 1);
	m_pagedTotal = nextTotal;
	QList<Row> droppedRows;
	for(auto it = m_pagedPages.begin(); it != m_pagedPages.end();)
	{
		const int p = it.key();
		const int pStart = p * m_pageSize;
		if(pStart >= m_pagedTotal)
		{
			droppedRows.append(it.value());
			m_pageLru.removeOne(p);
			m_requestedPages.remove(p);
			truncatedInvalidated.append(p);
			it = m_pagedPages.erase(it);
		}
		else if(pStart + int(it->size()) > m_pagedTotal)
		{
			const int keepLen = m_pagedTotal - pStart;
			for(int i = keepLen; i < it->size(); ++i)
			{
				droppedRows.append(it->at(i));
			}
			it->resize(keepLen);
			++it;
		}
		else
		{
			++it;
		}
	}
	const int totalPages = (m_pagedTotal + m_pageSize - 1) / m_pageSize;
	m_requestedPages.removeIf([totalPages](int p) { return p >= totalPages; });
	removeUnusedFromAll(droppedRows);
	endRemoveRows();
	emit countChanged();
	if(!droppedRows.isEmpty())
	{
		updatePagedRootColors();
		updatePinnedCount();
	}
	std::ranges::sort(truncatedInvalidated);
	for(const int p : std::as_const(truncatedInvalidated))
	{
		emit pageInvalidated(p);
	}
}

bool SessionListModel::updatePagedSession(const proto::SessionInfo& info)
{
	if(!m_paged || info.id.isEmpty() || m_pageSize <= 0)
	{
		return false;
	}
	const int pos = indexOf(info.id);
	if(pos < 0)
	{
		return false;
	}
	const int page = pos / m_pageSize;
	const int slot = pos % m_pageSize;
	auto it = m_pagedPages.find(page);
	if(it == m_pagedPages.end() || slot >= it->size())
	{
		return false;
	}
	m_all.insert(info.id, info);
	Row next = toRow(info);
	if(!next.rootId.isEmpty())
	{
		next.rootColorIndex = m_allRootColorIndices.value(next.rootId, -1);
	}
	if(it->at(slot) != next)
	{
		(*it)[slot] = std::move(next);
		emit dataChanged(index(pos), index(pos));
	}
	updatePagedRootColors();
	updatePinnedCount();
	return true;
}

bool SessionListModel::upsertPagedSession(const proto::SessionInfo& info, std::optional<int> authoritativeTotal)
{
	if(!m_paged || info.id.isEmpty() || m_pageSize <= 0)
	{
		return false;
	}
	const int contigPages = contiguousCachedPageCount();
	int contigCount = 0;
	for(int p = 0; p < contigPages; ++p)
	{
		contigCount += int(m_pagedPages.value(p).size());
	}
	if(contigPages == 0)
	{
		if(m_pagedTotal == 0)
		{
			beginInsertRows({}, 0, 0);
			m_all.insert(info.id, info);
			m_pagedPages.insert(0, {toRow(info)});
			touchPageLru(0);
			m_requestedPages.insert(0);
			m_pagedTotal = 1;
			endInsertRows();
			emit countChanged();
			if(authoritativeTotal.has_value() && *authoritativeTotal > m_pagedTotal)
			{
				setPagedTotal(*authoritativeTotal);
			}
			updatePagedRootColors();
			updatePinnedCount();
			return true;
		}
		const int pos = indexOf(info.id);
		if(pos >= 0)
		{
			updatePagedSession(info);
		}
		if(authoritativeTotal.has_value() && *authoritativeTotal != m_pagedTotal)
		{
			setPagedTotal(*authoritativeTotal);
		}
		return pos >= 0;
	}

	const int existingPos = indexOf(info.id);
	Row wanted = toRow(info);
	if(!wanted.rootId.isEmpty())
	{
		wanted.rootColorIndex = m_allRootColorIndices.value(wanted.rootId, -1);
	}
	if(existingPos >= 0 && existingPos < contigCount)
	{
		int targetPos = 0;
		bool placedBeforeEnd = false;
		for(int i = 0; i < contigCount; ++i)
		{
			if(i == existingPos)
			{
				continue;
			}
			if(before(wanted, rowAtSlot(i)))
			{
				placedBeforeEnd = true;
				break;
			}
			++targetPos;
		}
		if(!placedBeforeEnd && contigCount < m_pagedTotal)
		{
			return removePagedSession(info.id, authoritativeTotal.value_or(m_pagedTotal));
		}
		m_all.insert(info.id, info);
		const int oldPage = existingPos / m_pageSize;
		const int oldSlot = existingPos % m_pageSize;
		if(targetPos == existingPos)
		{
			QList<Row>& pageRows = m_pagedPages[oldPage];
			if(pageRows.at(oldSlot) != wanted)
			{
				pageRows[oldSlot] = std::move(wanted);
				emit dataChanged(index(existingPos), index(existingPos));
			}
		}
		else
		{
			const bool contentChanged = rowAtSlot(existingPos) != wanted;
			const int destRow = targetPos < existingPos ? targetPos : targetPos + 1;
			beginMoveRows({}, existingPos, existingPos, {}, destRow);
			m_pagedPages[oldPage].removeAt(oldSlot);
			const int targetPage = targetPos / m_pageSize;
			const int targetSlot = targetPos % m_pageSize;
			if(targetPos > existingPos)
			{
				for(int p = oldPage; p < targetPage; ++p)
				{
					m_pagedPages[p].append(m_pagedPages[p + 1].takeFirst());
				}
				m_pagedPages[targetPage].insert(targetSlot, wanted);
			}
			else
			{
				m_pagedPages[targetPage].insert(targetSlot, wanted);
				for(int p = targetPage; p < oldPage; ++p)
				{
					m_pagedPages[p + 1].prepend(m_pagedPages[p].takeLast());
				}
			}
			endMoveRows();
			if(contentChanged)
			{
				emit dataChanged(index(targetPos), index(targetPos));
			}
		}
		if(authoritativeTotal.has_value() && *authoritativeTotal != m_pagedTotal)
		{
			setPagedTotal(*authoritativeTotal);
		}
		updatePagedRootColors();
		updatePinnedCount();
		return true;
	}
	if(existingPos >= contigCount)
	{
		if(before(wanted, rowAtSlot(contigCount - 1)))
		{
			const int targetTotal = authoritativeTotal.value_or(m_pagedTotal);
			removePagedSession(info.id);
			return upsertPagedSession(info, targetTotal);
		}
		updatePagedSession(info);
		if(authoritativeTotal.has_value() && *authoritativeTotal != m_pagedTotal)
		{
			setPagedTotal(*authoritativeTotal);
		}
		return true;
	}

	int insertPos = 0;
	bool foundInContig = false;
	for(int i = 0; i < contigCount; ++i)
	{
		if(before(wanted, rowAtSlot(i)))
		{
			foundInContig = true;
			break;
		}
		++insertPos;
	}
	if(foundInContig || (contigCount == m_pagedTotal && m_pagedPages.contains(insertPos / m_pageSize)))
	{
		const int startPage = insertPos / m_pageSize;
		const int startSlot = insertPos % m_pageSize;
		const int oldTotal = m_pagedTotal;
		beginInsertRows({}, insertPos, insertPos);
		m_all.insert(info.id, info);
		m_pagedTotal = oldTotal + 1;
		m_pagedPages[startPage].insert(startSlot, wanted);
		QList<Row> droppedRows;
		for(int p = startPage; p < contigPages; ++p)
		{
			if(m_pagedPages[p].size() <= m_pageSize)
			{
				break;
			}
			Row carry = m_pagedPages[p].takeLast();
			if(p + 1 < contigPages)
			{
				m_pagedPages[p + 1].prepend(std::move(carry));
			}
			else
			{
				droppedRows.append(std::move(carry));
			}
		}
		QList<int> nonContigPages;
		for(auto it = m_pagedPages.cbegin(); it != m_pagedPages.cend(); ++it)
		{
			if(it.key() > contigPages)
			{
				nonContigPages.append(it.key());
			}
		}
		std::ranges::sort(nonContigPages);
		for(const int p : std::as_const(nonContigPages))
		{
			const QList<Row> removed = m_pagedPages.take(p);
			m_pageLru.removeOne(p);
			m_requestedPages.remove(p);
			droppedRows.append(removed);
		}
		QList<int> invalidatedPages = nonContigPages;
		for(auto it = m_requestedPages.begin(); it != m_requestedPages.end();)
		{
			if(*it >= contigPages)
			{
				if(!invalidatedPages.contains(*it))
				{
					invalidatedPages.append(*it);
				}
				it = m_requestedPages.erase(it);
			}
			else
			{
				++it;
			}
		}
		std::ranges::sort(invalidatedPages);
		removeUnusedFromAll(droppedRows);
		endInsertRows();
		emit countChanged();
		for(const int p : std::as_const(nonContigPages))
		{
			const int pageStart = p * m_pageSize;
			const int pageEnd = std::min(m_pagedTotal - 1, pageStart + m_pageSize - 1);
			if(pageStart >= 0 && pageStart <= pageEnd)
			{
				emit dataChanged(index(pageStart), index(pageEnd));
			}
		}
		for(const int p : std::as_const(invalidatedPages))
		{
			emit pageInvalidated(p);
		}
		if(authoritativeTotal.has_value() && *authoritativeTotal != m_pagedTotal)
		{
			setPagedTotal(*authoritativeTotal);
		}
		updatePagedRootColors();
		updatePinnedCount();
		return true;
	}

	const int nextTotal = authoritativeTotal.value_or(m_pagedTotal + 1);
	if(nextTotal != m_pagedTotal)
	{
		setPagedTotal(nextTotal);
		return true;
	}
	return false;
}

bool SessionListModel::removePagedSession(const QString& sessionId, std::optional<int> authoritativeTotal)
{
	if(!m_paged || sessionId.isEmpty() || m_pageSize <= 0)
	{
		return false;
	}
	const int pos = indexOf(sessionId);
	if(pos < 0)
	{
		if(authoritativeTotal.has_value())
		{
			setPagedTotal(*authoritativeTotal);
		}
		return false;
	}
	const int startPage = pos / m_pageSize;
	const int slot = pos % m_pageSize;
	auto startIt = m_pagedPages.find(startPage);
	if(startIt == m_pagedPages.end() || slot >= startIt->size())
	{
		return false;
	}
	QList<int> invalidatedPages;
	QList<int> invalidatedRangePages;
	beginRemoveRows({}, pos, pos);
	m_all.remove(sessionId);
	const int oldTotal = m_pagedTotal;
	m_pagedTotal = std::max(0, m_pagedTotal - 1);
	int lastContig = startPage;
	while(m_pagedPages.contains(lastContig + 1))
	{
		++lastContig;
	}
	startIt->removeAt(slot);
	for(int p = startPage; p < lastContig; ++p)
	{
		QList<Row>& cur = m_pagedPages[p];
		QList<Row>& next = m_pagedPages[p + 1];
		if(!next.isEmpty())
		{
			cur.append(next.takeFirst());
		}
	}
	QList<Row> droppedRows;
	const bool lastContigIsLastPage = oldTotal <= (lastContig + 1) * m_pageSize;
	const int expectedLastContigSize = std::min(m_pageSize, std::max(0, m_pagedTotal - lastContig * m_pageSize));
	if(lastContigIsLastPage && m_pagedPages.value(lastContig).size() == expectedLastContigSize)
	{
		if(m_pagedPages.value(lastContig).isEmpty())
		{
			m_pagedPages.remove(lastContig);
			m_pageLru.removeOne(lastContig);
			m_requestedPages.remove(lastContig);
		}
	}
	else
	{
		const QList<Row> removed = m_pagedPages.take(lastContig);
		m_pageLru.removeOne(lastContig);
		m_requestedPages.remove(lastContig);
		droppedRows.append(removed);
		invalidatedPages.append(lastContig);
		invalidatedRangePages.append(lastContig);
	}
	QList<int> nonContigPages;
	for(auto it = m_pagedPages.cbegin(); it != m_pagedPages.cend(); ++it)
	{
		if(it.key() > lastContig)
		{
			nonContigPages.append(it.key());
		}
	}
	std::ranges::sort(nonContigPages);
	for(const int p : std::as_const(nonContigPages))
	{
		const QList<Row> removed = m_pagedPages.take(p);
		m_pageLru.removeOne(p);
		m_requestedPages.remove(p);
		droppedRows.append(removed);
		invalidatedPages.append(p);
		invalidatedRangePages.append(p);
	}
	const int totalPages = (m_pagedTotal + m_pageSize - 1) / m_pageSize;
	for(auto it = m_requestedPages.begin(); it != m_requestedPages.end();)
	{
		if(*it >= totalPages || (*it >= startPage && !m_pagedPages.contains(*it)))
		{
			if(!invalidatedPages.contains(*it))
			{
				invalidatedPages.append(*it);
			}
			it = m_requestedPages.erase(it);
		}
		else
		{
			++it;
		}
	}
	removeUnusedFromAll(droppedRows);
	endRemoveRows();
	for(const int p : std::as_const(invalidatedRangePages))
	{
		const int pageStart = p * m_pageSize;
		const int pageEnd = std::min(m_pagedTotal - 1, pageStart + m_pageSize - 1);
		if(pageStart >= 0 && pageStart <= pageEnd)
		{
			emit dataChanged(index(pageStart), index(pageEnd));
		}
	}
	std::ranges::sort(invalidatedPages);
	for(const int page : std::as_const(invalidatedPages))
	{
		emit pageInvalidated(page);
	}
	emit countChanged();
	updatePagedRootColors();
	updatePinnedCount();
	if(authoritativeTotal.has_value() && *authoritativeTotal != m_pagedTotal)
	{
		setPagedTotal(*authoritativeTotal);
	}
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
	if(!m_paged)
	{
		for(qsizetype i = 0; i < m_rows.size(); ++i)
		{
			if(m_rows[i].loaded && m_rows[i].id == sessionId)
			{
				return int(i);
			}
		}
		return -1;
	}
	if(m_pageSize <= 0)
	{
		return -1;
	}
	for(auto it = m_pagedPages.cbegin(); it != m_pagedPages.cend(); ++it)
	{
		const int base = it.key() * m_pageSize;
		const QList<Row>& rows = it.value();
		for(qsizetype i = 0; i < rows.size(); ++i)
		{
			if(rows[i].loaded && rows[i].id == sessionId)
			{
				const int pos = base + int(i);
				return pos < m_pagedTotal ? pos : -1;
			}
		}
	}
	return -1;
}

bool SessionListModel::isLiveAt(int row) const
{
	const Row& item = rowAtSlot(row);
	return item.loaded && item.live;
}
bool SessionListModel::isPinnedAt(int row) const
{
	const Row& item = rowAtSlot(row);
	return item.loaded && item.pinned;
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

QList<SessionListModel::Row> SessionListModel::buildWantedRows()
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
	return wanted;
}

// Brings m_rows to the wanted list with the fewest row operations: removes what is gone,
// then goes through the wanted rows in order and moves, inserts or updates each one.
void SessionListModel::rebuild()
{
	const QList<Row> wanted = buildWantedRows();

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
	if(!m_paged)
	{
		m_pinnedCount = static_cast<int>(std::ranges::count_if(m_rows, [](const Row& row) { return row.loaded && row.pinned; }));
	}
	else
	{
		int pinned = 0;
		for(auto it = m_pagedPages.cbegin(); it != m_pagedPages.cend(); ++it)
		{
			const int base = it.key() * m_pageSize;
			const QList<Row>& rows = it.value();
			for(qsizetype i = 0; i < rows.size(); ++i)
			{
				if(base + int(i) >= m_pagedTotal)
				{
					break;
				}
				if(rows[i].loaded && rows[i].pinned)
				{
					++pinned;
				}
			}
		}
		m_pinnedCount = pinned;
	}
	if(m_pinnedCount != oldPinnedCount)
	{
		emit pinnedCountChanged();
	}
}

void SessionListModel::updatePagedRootColors()
{
	QSet<QString> rootIds;
	for(auto it = m_pagedPages.cbegin(); it != m_pagedPages.cend(); ++it)
	{
		for(const Row& row : it.value())
		{
			if(row.loaded && !row.rootId.isEmpty())
			{
				rootIds.insert(row.rootId);
			}
		}
	}
	m_allRootColorIndices = assignRootColorIndices(rootIds);
	for(auto it = m_pagedPages.begin(); it != m_pagedPages.end(); ++it)
	{
		const int base = it.key() * m_pageSize;
		QList<Row>& rows = it.value();
		for(qsizetype i = 0; i < rows.size(); ++i)
		{
			if(!rows[i].loaded || rows[i].rootId.isEmpty())
			{
				continue;
			}
			const int pos = base + int(i);
			if(pos >= m_pagedTotal)
			{
				break;
			}
			const int colorIdx = m_allRootColorIndices.value(rows[i].rootId, -1);
			if(rows[i].rootColorIndex != colorIdx)
			{
				rows[i].rootColorIndex = colorIdx;
				emit dataChanged(index(pos), index(pos), {RootColorIndexRole});
			}
		}
	}
}

void SessionListModel::refreshPagedKnown()
{
	for(auto pageIt = m_pagedPages.begin(); pageIt != m_pagedPages.end(); ++pageIt)
	{
		const int base = pageIt.key() * m_pageSize;
		QList<Row>& rows = pageIt.value();
		for(qsizetype i = 0; i < rows.size(); ++i)
		{
			if(!rows[i].loaded)
			{
				continue;
			}
			const int pos = base + int(i);
			if(pos >= m_pagedTotal)
			{
				break;
			}
			const auto it = m_all.constFind(rows[i].id);
			if(it == m_all.constEnd())
			{
				continue;
			}
			Row updated = toRow(*it);
			updated.rootColorIndex = rows[i].rootColorIndex;
			if(rows[i] != updated)
			{
				rows[i] = std::move(updated);
				emit dataChanged(index(pos), index(pos));
			}
		}
	}
	updatePagedRootColors();
}
int SessionListModel::rowCount(const QModelIndex& parent) const
{
	return parent.isValid() ? 0 : count();
}

QVariant SessionListModel::data(const QModelIndex& index, int role) const
{
	if(!index.isValid() || index.row() < 0 || index.row() >= count())
	{
		return {};
	}
	const Row& row = rowAtSlot(index.row());
	if(m_paged && m_pageSize > 0)
	{
		const int page = index.row() / m_pageSize;
		if(row.loaded)
		{
			touchPageLru(page);
		}
		else if(!m_requestedPages.contains(page))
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
	if(row < 0 || row >= count())
	{
		return {};
	}
	const Row& item = rowAtSlot(row);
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
