#include "workspace/session_list_model.h"

#include "proto/todo_progress.h"
#include "workspace/toast_text.h"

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
	m_all.clear();
	for(const proto::SessionInfo& info : sessions)
	{
		m_all.insert(info.id, info);
	}
	rebuild();
}

void SessionListModel::setFilter(const QString& filter)
{
	if(filter == m_filter)
	{
		return;
	}
	m_filter = filter;
	rebuild();
	emit filterChanged();
}

void SessionListModel::setCreatorFilter(CreatorFilter filter)
{
	if(filter == m_creatorFilter)
	{
		return;
	}
	m_creatorFilter = filter;
	rebuild();
	emit creatorFilterChanged();
}

void SessionListModel::setCreatorId(const QString& id)
{
	if(id == m_creatorId)
	{
		return;
	}
	m_creatorId = id;
	if(m_creatorFilter == CreatorFilter::ByCreator)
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
	rebuild();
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
	if(cwdUpdated || creatorFilterUpdated || (m_creatorFilter == CreatorFilter::ByCreator && creatorIdUpdated))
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
	rebuild();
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
	for(qsizetype i = 0; i < m_rows.size(); ++i)
	{
		if(m_rows[i].id == sessionId)
		{
			return int(i);
		}
	}
	return -1;
}


bool SessionListModel::isLiveAt(int row) const
{
	return row >= 0 && row < m_rows.size() && m_rows[row].live;
}

bool SessionListModel::isPinnedAt(int row) const
{
	return row >= 0 && row < m_rows.size() && m_rows[row].pinned;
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
	m_pinnedCount = static_cast<int>(std::ranges::count_if(m_rows, [](const Row& row) { return row.pinned; }));
	if(count() != oldCount)
	{
		emit countChanged();
	}
	if(m_pinnedCount != oldPinnedCount)
	{
		emit pinnedCountChanged();
	}
}

int SessionListModel::rowCount(const QModelIndex& parent) const
{
	return parent.isValid() ? 0 : int(m_rows.size());
}

QVariant SessionListModel::data(const QModelIndex& index, int role) const
{
	if(!index.isValid() || index.row() >= m_rows.size())
	{
		return {};
	}
	return roleData(m_rows[index.row()], role);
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
		return displayTitle(row.id, row.title, row.name, row.cwd);
	case CwdRole:
		return row.cwd;
	case DirNameRole:
		return lastComponent(row.cwd);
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
		return stateName(row.state);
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
		return row.id == m_currentId;
	case IsTileRole:
		return m_tileIds.contains(row.id);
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
	};
}

} // namespace refgui::workspace
