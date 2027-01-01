#include "client/backend.h"
#include "coro_test.h"
#include "fake_backend.h"
#include "workspace/backend_config.h"
#include "workspace/connection.h"
#include "workspace/session_directory.h"
#include "workspace/session_list_model.h"

#include <QJsonArray>
#include <QSignalSpy>
#include <QtTest>

using namespace Qt::StringLiterals;
using namespace refgui;
using namespace refgui::test;
using refgui::client::Backend;
using refgui::workspace::BackendConfig;
using refgui::workspace::SessionDirectory;
using refgui::workspace::SessionListModel;

namespace
{

constexpr int RefetchTimeoutMs = 3000;   // the history is refetched a second after a change, at once when a live session closes
constexpr int ReconnectTimeoutMs = 8000; // the backend retries after a second
constexpr int BeforeDebounceMs = 800;    // shorter than the history's one second debounce
constexpr int DebounceWaitMs = 600;      // between the two frames of the debounce test
constexpr int OneDebounceMs = 800;       // the first change's debounce ends 400 ms after the wait

proto::SessionInfo session(const QString& id, qint64 created, qint64 updated = 0)
{
	proto::SessionInfo info;
	info.id = id;
	info.cwd = u"/home/me/project"_s;
	info.live = true;
	info.createdAt = created;
	info.updatedAt = updated == 0 ? created : updated;
	info.model = {u"p"_s, u"m"_s, std::nullopt};
	return info;
}

proto::SessionInfo stored(const QString& id, qint64 created, qint64 updated = 0)
{
	proto::SessionInfo info = session(id, created, updated);
	info.live = false;
	return info;
}

QStringList ids(const SessionListModel& model)
{
	QStringList list;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		list.append(model.data(model.index(row), SessionListModel::SessionIdRole).toString());
	}
	return list;
}

QJsonObject infoJson(const QString& id, qint64 created, bool live)
{
	return sessionInfoJson(id, {.title = u"T "_s + id, .createdAt = created, .live = live});
}

} // namespace

class TstSessionList : public QObject
{
	Q_OBJECT

private slots:
	void sortsLiveByCreationAndHistoryByUpdate();
	void keepsRowsOfSessionsThatStay();
	void movesInsteadOfRecreating();
	void filtersIgnoringCase();
	void filtersByCreatorModeAndKeywords();
	void resolvesRootTaskAcrossParentChain();
	void assignsConflictFreeRootColorIndices();
	void derivesRoles();
	void todoBadgeLeavesCancelledItemsOut();
	void waitingForAnAnswerNeedsTheUserLikeWaitingForPermission();
	void historyRowsAreLabelledByTitle();
	void marksCurrentAndTiles();
	void directoryLoadsAndFollowsFrames();
	void directoryHistoryHidesLiveSessions();
	void directoryRefreshesHistoryAtOnceWhenALiveSessionCloses();
	void directoryHistoryDebounceIsNotPostponedByLaterFrames();
	void watchAllIsSentAgainAfterAReconnect();
	void connectionKnowsWhetherTheBackendIsLocal();
	void configLoadsAgentsModelsAndMcp();
	void liveOrderSortsRunningSessionsAndPlacesNewSessionsFirst();
	void historyFiltersCwdResolvesLiveCreatorsDebouncesAndDropsStale();
	void pinnedSessionsSortFirstByPinnedAtAndExposePinnedRoles();
	void pagedHistoryModelRequestsPagesAndDropsStale();
	void pagedSparseStorageAndLruEviction();
	void refreshPagedAvoidsCollapseAndPreservesLaterPages();
	void directoryPagedMemoryRemainsBoundedAcrossManyPages();
	void sortsHistoryByClosedAtWithUpdatedAtFallbackAndIdDescTieBreak();
	void incrementalHistoryChangedUpdatesAtTopWithoutExtraRpcOrClearingLaterPages();
	void nonTopHistoryChangedPreservesVisibleRowsAndRefreshesPage0OnReturnToTop();
	void sessionsFrameResumeAndCloseCoordinateWithoutDuplicateHistoryRpc();
	void infoEventUpdatesAttachedOnlyChangesOnKnownLiveSessions();
};

void TstSessionList::sortsLiveByCreationAndHistoryByUpdate()
{
	SessionListModel live;
	live.setSessions({session(u"a"_s, 1, 90), session(u"b"_s, 3, 10), session(u"c"_s, 2, 50)});
	QCOMPARE(ids(live), (QStringList{u"b"_s, u"c"_s, u"a"_s}));

	SessionListModel history;
	history.setSessions({stored(u"a"_s, 1, 90), stored(u"b"_s, 3, 10), stored(u"c"_s, 2, 50)});
	QCOMPARE(ids(history), (QStringList{u"a"_s, u"c"_s, u"b"_s}));

	// Together, the live ones come first.
	SessionListModel both;
	both.setSessions({stored(u"old"_s, 1, 99), session(u"live"_s, 2, 5)});
	QCOMPARE(ids(both), (QStringList{u"live"_s, u"old"_s}));
}

void TstSessionList::keepsRowsOfSessionsThatStay()
{
	SessionListModel model;
	model.setSessions({session(u"a"_s, 1), session(u"b"_s, 2)});
	QSignalSpy inserted(&model, &QAbstractItemModel::rowsInserted);
	QSignalSpy removed(&model, &QAbstractItemModel::rowsRemoved);
	QSignalSpy changed(&model, &QAbstractItemModel::dataChanged);
	QSignalSpy countChanged(&model, &SessionListModel::countChanged);

	proto::SessionInfo renamed = session(u"b"_s, 2);
	renamed.name = u"Renamed"_s;
	model.setSessions({session(u"a"_s, 1), renamed, session(u"c"_s, 3)});
	QCOMPARE(inserted.count(), 1);
	QCOMPARE(removed.count(), 0);
	QCOMPARE(changed.count(), 1);
	QCOMPARE(countChanged.count(), 1);
	QCOMPARE(ids(model), (QStringList{u"c"_s, u"b"_s, u"a"_s}));

	model.setSessions({session(u"c"_s, 3)});
	QCOMPARE(removed.count(), 2);

	// The same list again changes nothing.
	changed.clear();
	inserted.clear();
	model.setSessions({session(u"c"_s, 3)});
	QCOMPARE(changed.count(), 0);
	QCOMPARE(inserted.count(), 0);
}

void TstSessionList::movesInsteadOfRecreating()
{
	SessionListModel model;
	model.setSessions({stored(u"a"_s, 1, 30), stored(u"b"_s, 2, 20), stored(u"c"_s, 3, 10)});
	QSignalSpy moved(&model, &QAbstractItemModel::rowsMoved);
	QSignalSpy inserted(&model, &QAbstractItemModel::rowsInserted);
	QSignalSpy removed(&model, &QAbstractItemModel::rowsRemoved);

	model.setSessions({stored(u"a"_s, 1, 30), stored(u"b"_s, 2, 20), stored(u"c"_s, 3, 40)});
	QCOMPARE(ids(model), (QStringList{u"c"_s, u"a"_s, u"b"_s}));
	QCOMPARE(moved.count(), 1);
	QCOMPARE(inserted.count(), 0);
	QCOMPARE(removed.count(), 0);
}

void TstSessionList::filtersIgnoringCase()
{
	SessionListModel model;
	proto::SessionInfo a = session(u"ses_aaa"_s, 1);
	a.title = u"Fix the Parser"_s;
	proto::SessionInfo b = session(u"ses_bbb"_s, 2);
	b.name = u"docs"_s;
	b.cwd = u"/srv/Website"_s;
	model.setSessions({a, b});

	model.setFilter(u"PARSER"_s);
	QCOMPARE(ids(model), (QStringList{u"ses_aaa"_s}));
	model.setFilter(u"website"_s);
	QCOMPARE(ids(model), (QStringList{u"ses_bbb"_s}));
	model.setFilter(u"ses_"_s);
	QCOMPARE(model.count(), 2);
	model.setFilter(u"nothing"_s);
	QCOMPARE(model.count(), 0);
	QVERIFY(model.contains(u"ses_aaa"_s)); // filtered out, not gone
	model.setFilter({});
	QCOMPARE(model.count(), 2);
}

void TstSessionList::filtersByCreatorModeAndKeywords()
{
	SessionListModel model;
	proto::SessionInfo root1 = session(u"ses_root1"_s, 1);
	root1.name = u"Planner"_s;
	root1.title = u"Plan refactor"_s;
	proto::SessionInfo root2 = session(u"ses_root2"_s, 2);
	root2.name = u"Reviewer"_s;
	root2.title = u"Code review"_s;
	proto::SessionInfo child1a = session(u"ses_c1a"_s, 3);
	child1a.name = u"worker-a"_s;
	child1a.parent = u"ses_root1"_s;
	proto::SessionInfo child1b = session(u"ses_c1b"_s, 4);
	child1b.name = u"worker-b"_s;
	child1b.parent = u"ses_root1"_s;
	proto::SessionInfo child2 = session(u"ses_c2"_s, 5);
	child2.name = u"worker-c"_s;
	child2.parent = u"ses_root2"_s;
	proto::SessionInfo oldChild = stored(u"ses_old"_s, 0, 10);
	oldChild.title = u"Old child"_s;
	oldChild.parent = u"ses_root1"_s;
	model.setSessions({root1, root2, child1a, child1b, child2, oldChild});

	QCOMPARE(model.count(), 6);
	QCOMPARE(model.get(u"ses_root1"_s).value(u"parentId"_s).toString(), QString());
	QCOMPARE(model.get(u"ses_c1a"_s).value(u"parentId"_s).toString(), u"ses_root1"_s);
	QCOMPARE(model.get(u"ses_c1a"_s).value(u"creatorName"_s).toString(), u"Plan refactor"_s);

	model.setCreatorFilter(SessionListModel::CreatorFilter::UserCreated);
	QCOMPARE(ids(model), (QStringList{u"ses_root2"_s, u"ses_root1"_s}));

	model.setCreatorId(u"ses_root1"_s);
	model.setCreatorFilter(SessionListModel::CreatorFilter::ByCreator);
	QCOMPARE(ids(model), (QStringList{u"ses_c1b"_s, u"ses_c1a"_s, u"ses_old"_s}));

	// Empty creatorId in ByCreator mode matches user-created sessions.
	model.setCreatorId({});
	QCOMPARE(ids(model), (QStringList{u"ses_root2"_s, u"ses_root1"_s}));

	model.setCreatorFilter(SessionListModel::CreatorFilter::All);
	model.setFilter(u"planner"_s);
	QCOMPARE(ids(model), (QStringList{u"ses_c1b"_s, u"ses_c1a"_s, u"ses_root1"_s, u"ses_old"_s}));
	model.setFilter(u"ses_root2"_s);
	QCOMPARE(ids(model), (QStringList{u"ses_c2"_s, u"ses_root2"_s}));
	model.setFilter(u"code review"_s);
	QCOMPARE(ids(model), (QStringList{u"ses_c2"_s, u"ses_root2"_s}));

	model.setCreatorId(u"ses_root1"_s);
	model.setCreatorFilter(SessionListModel::CreatorFilter::ByCreator);
	model.setFilter(u"worker-b"_s);
	QCOMPARE(ids(model), (QStringList{u"ses_c1b"_s}));
}

void TstSessionList::resolvesRootTaskAcrossParentChain()
{
	SessionListModel model;
	proto::SessionInfo root = session(u"ses_root"_s, 1);
	root.name = u"Coordinator"_s;
	proto::SessionInfo child = session(u"ses_child"_s, 2);
	child.name = u"Sub"_s;
	child.parent = u"ses_root"_s;
	proto::SessionInfo grand = session(u"ses_grand"_s, 3);
	grand.name = u"Leaf"_s;
	grand.parent = u"ses_child"_s;
	proto::SessionInfo orphan = session(u"ses_orphan"_s, 4);
	orphan.name = u"Orphan"_s;
	orphan.parent = u"ses_gone"_s;
	proto::SessionInfo cycA = session(u"ses_ca"_s, 5);
	cycA.parent = u"ses_cb"_s;
	proto::SessionInfo cycB = session(u"ses_cb"_s, 6);
	cycB.parent = u"ses_ca"_s;
	model.setSessions({root, child, grand, orphan, cycA, cycB});

	QCOMPARE(model.get(u"ses_root"_s).value(u"rootId"_s).toString(), QString());
	QCOMPARE(model.get(u"ses_root"_s).value(u"rootName"_s).toString(), QString());
	QCOMPARE(model.get(u"ses_child"_s).value(u"rootId"_s).toString(), u"ses_root"_s);
	QCOMPARE(model.get(u"ses_child"_s).value(u"rootName"_s).toString(), u"Coordinator"_s);
	QCOMPARE(model.get(u"ses_grand"_s).value(u"rootId"_s).toString(), u"ses_root"_s);
	QCOMPARE(model.get(u"ses_grand"_s).value(u"rootName"_s).toString(), u"Coordinator"_s);
	QCOMPARE(model.get(u"ses_orphan"_s).value(u"rootId"_s).toString(), u"ses_gone"_s);
	QCOMPARE(model.get(u"ses_orphan"_s).value(u"rootName"_s).toString(), u"ses_gone"_s);
	QVERIFY(!model.get(u"ses_ca"_s).value(u"rootId"_s).toString().isEmpty());
	QVERIFY(!model.get(u"ses_cb"_s).value(u"rootId"_s).toString().isEmpty());

	// Renaming the root emits dataChanged on descendants and updates rootName.
	QSignalSpy changed(&model, &QAbstractItemModel::dataChanged);
	root.name = u"Boss"_s;
	model.setSessions({root, child, grand, orphan, cycA, cycB});
	QVERIFY(changed.count() >= 3);
	QCOMPARE(model.get(u"ses_grand"_s).value(u"rootName"_s).toString(), u"Boss"_s);
}

void TstSessionList::assignsConflictFreeRootColorIndices()
{
	SessionListModel model;
	// All 7 root ids end with ASCII codes spaced by 7 (48, 55, 69, 76, 83, 90, 97), so hash % 7 collides.
	const QStringList rootIds{u"ses_0"_s, u"ses_7"_s, u"ses_E"_s, u"ses_L"_s, u"ses_S"_s, u"ses_Z"_s, u"ses_a"_s};
	QList<proto::SessionInfo> sessions;
	qint64 ts = 1;
	for(const QString& rootId : rootIds)
	{
		proto::SessionInfo root = session(rootId, ts++);
		proto::SessionInfo child = session(rootId + u"_c1"_s, ts++);
		child.parent = rootId;
		sessions.append(root);
		sessions.append(child);
	}
	proto::SessionInfo sibling = session(u"ses_0_c2"_s, ts++);
	sibling.parent = u"ses_0"_s;
	proto::SessionInfo grandchild = session(u"ses_0_gc"_s, ts++);
	grandchild.parent = u"ses_0_c1"_s;
	sessions.append(sibling);
	sessions.append(grandchild);
	model.setSessions(sessions);

	// Root sessions have no rootId and get -1.
	QCOMPARE(model.get(u"ses_0"_s).value(u"rootColorIndex"_s).toInt(), -1);

	// Children of the same root share the exact same rootColorIndex.
	const int firstColor = model.get(u"ses_0_c1"_s).value(u"rootColorIndex"_s).toInt();
	QVERIFY(firstColor >= 0 && firstColor < 7);
	QCOMPARE(model.get(u"ses_0_c2"_s).value(u"rootColorIndex"_s).toInt(), firstColor);
	QCOMPARE(model.get(u"ses_0_gc"_s).value(u"rootColorIndex"_s).toInt(), firstColor);
	QCOMPARE(model.data(model.index(model.indexOf(u"ses_0_c1"_s)), SessionListModel::RootColorIndexRole).toInt(), firstColor);

	// All 7 concurrent colliding roots receive distinct color indices 0..6.
	QSet<int> distinct;
	QList<int> beforeAddingNewer;
	for(const QString& rootId : rootIds)
	{
		const int idx = model.get(rootId + u"_c1"_s).value(u"rootColorIndex"_s).toInt();
		QVERIFY(idx >= 0 && idx < 7);
		distinct.insert(idx);
		beforeAddingNewer.append(idx);
	}
	QCOMPARE(distinct.size(), qsizetype(7));

	// Filtering keeps the same rootColorIndex computed across all live sessions.
	model.setFilter(u"ses_7_c1"_s);
	QCOMPARE(model.count(), 1);
	QCOMPARE(model.data(model.index(0), SessionListModel::RootColorIndexRole).toInt(), beforeAddingNewer[1]);
	model.setFilter({});

	// Adding a lexicographically newer root preserves all earlier roots' color indices.
	proto::SessionInfo newerRoot = session(u"ses_h"_s, ts++);
	proto::SessionInfo newerChild = session(u"ses_h_c1"_s, ts++);
	newerChild.parent = u"ses_h"_s;
	sessions.append(newerRoot);
	sessions.append(newerChild);
	model.setSessions(sessions);
	for(qsizetype i = 0; i < rootIds.size(); ++i)
	{
		QCOMPARE(model.get(rootIds[i] + u"_c1"_s).value(u"rootColorIndex"_s).toInt(), beforeAddingNewer[i]);
	}
	const int eighthIdx = model.get(u"ses_h_c1"_s).value(u"rootColorIndex"_s).toInt();
	QVERIFY(eighthIdx >= 0 && eighthIdx < 7);
}

void TstSessionList::waitingForAnAnswerNeedsTheUserLikeWaitingForPermission()
{
	SessionListModel model;
	proto::SessionInfo info = session(u"a"_s, 1);
	info.status.state = proto::SessionStatus::State::WaitingQuestion;
	model.setSessions({info});

	const QModelIndex row = model.index(0);
	QCOMPARE(row.data(SessionListModel::StateRole).toString(), u"waiting_question"_s);
	QVERIFY(row.data(SessionListModel::HasPermissionRole).toBool());
}

void TstSessionList::todoBadgeLeavesCancelledItemsOut()
{
	SessionListModel model;
	proto::SessionInfo info = session(u"a"_s, 1);
	info.todos = {{u"x"_s, proto::TodoStatus::Completed}, {u"y"_s, proto::TodoStatus::Cancelled}, {u"z"_s, proto::TodoStatus::Pending}};
	model.setSessions({info});

	QCOMPARE(model.index(0).data(SessionListModel::TodoDoneRole).toInt(), 1);
	QCOMPARE(model.index(0).data(SessionListModel::TodoTotalRole).toInt(), 2);
	QVERIFY(!model.index(0).data(SessionListModel::TodoAllDoneRole).toBool());

	info.todos[2].status = proto::TodoStatus::Cancelled;
	model.setSessions({info});

	QCOMPARE(model.index(0).data(SessionListModel::TodoDoneRole).toInt(), 1);
	QCOMPARE(model.index(0).data(SessionListModel::TodoTotalRole).toInt(), 1);
	QVERIFY(model.index(0).data(SessionListModel::TodoAllDoneRole).toBool());
}

void TstSessionList::derivesRoles()
{
	SessionListModel model;
	proto::SessionInfo info = session(u"a"_s, 1);
	info.status.state = proto::SessionStatus::State::WaitingPermission;
	info.model.variant = u"high"_s;
	info.todos = {{u"x"_s, proto::TodoStatus::Completed}, {u"y"_s, proto::TodoStatus::Pending}};
	info.lastError = u"boom"_s;
	info.busySince = 77;
	model.setSessions({info});

	const QModelIndex row = model.index(0);
	QCOMPARE(row.data(SessionListModel::DisplayTitleRole).toString(), u"project"_s);
	QCOMPARE(row.data(SessionListModel::DirNameRole).toString(), u"project"_s);
	QCOMPARE(row.data(SessionListModel::ModelLabelRole).toString(), u"m · high"_s);
	QCOMPARE(row.data(SessionListModel::StateRole).toString(), u"waiting_permission"_s);
	QVERIFY(row.data(SessionListModel::HasPermissionRole).toBool());
	QCOMPARE(row.data(SessionListModel::TodoDoneRole).toInt(), 1);
	QCOMPARE(row.data(SessionListModel::TodoTotalRole).toInt(), 2);
	QVERIFY(!row.data(SessionListModel::TodoAllDoneRole).toBool());
	QVERIFY(row.data(SessionListModel::HasErrorRole).toBool());
	QCOMPARE(row.data(SessionListModel::BusySinceRole).toLongLong(), 77);
	QVERIFY(row.data(SessionListModel::IsLiveRole).toBool());

	info.title = u"A title"_s;
	model.setSessions({info});
	QCOMPARE(model.index(0).data(SessionListModel::DisplayTitleRole).toString(), u"A title"_s);
	info.name = u"Mine"_s;
	model.setSessions({info});
	QCOMPARE(model.index(0).data(SessionListModel::DisplayTitleRole).toString(), u"A title"_s);
	info.title.clear();
	model.setSessions({info});
	QCOMPARE(model.index(0).data(SessionListModel::DisplayTitleRole).toString(), u"Mine"_s);
	info.name.clear();
	info.cwd.clear();
	model.setSessions({info});
	QCOMPARE(model.index(0).data(SessionListModel::DisplayTitleRole).toString(), u"a"_s);
}

void TstSessionList::historyRowsAreLabelledByTitle()
{
	SessionListModel model;
	proto::SessionInfo titled = stored(u"titled"_s, 3);
	titled.name = u"parser-fix"_s;
	titled.title = u"Fix  parser\npanic "_s;
	proto::SessionInfo named = stored(u"named"_s, 2);
	named.name = u"bench-ideas"_s;
	proto::SessionInfo bare = stored(u"bare"_s, 1);
	proto::SessionInfo live = session(u"live"_s, 4);
	live.name = u"live-name"_s;
	live.title = u"A title"_s;
	proto::SessionInfo noCwd = stored(u"ses_bare"_s, 0);
	noCwd.cwd.clear();
	model.setSessions({titled, named, bare, live, noCwd});

	const auto label = [&](const QString& id) {
		const QStringList order = ids(model);
		return model.index(int(order.indexOf(id))).data(SessionListModel::DisplayTitleRole).toString();
	};
	QCOMPARE(label(u"titled"_s), u"Fix parser panic"_s); // the title on one line, not the name
	QCOMPARE(label(u"named"_s), u"bench-ideas"_s); // no title: the name
	QCOMPARE(label(u"bare"_s), u"project"_s); // neither: the directory
	QCOMPARE(label(u"live"_s), u"A title"_s); // live sessions use the same title-first rule
	QCOMPARE(label(u"ses_bare"_s), u"ses_bare"_s); // no title, name, or directory: the id
}

void TstSessionList::marksCurrentAndTiles()
{
	SessionListModel model;
	model.setSessions({session(u"a"_s, 1), session(u"b"_s, 2)});
	QSignalSpy changed(&model, &QAbstractItemModel::dataChanged);

	model.setCurrentId(u"a"_s);
	QCOMPARE(changed.count(), 1);
	QVERIFY(model.index(1).data(SessionListModel::IsCurrentRole).toBool());
	QVERIFY(!model.index(0).data(SessionListModel::IsCurrentRole).toBool());

	model.setTileIds({u"b"_s});
	QVERIFY(model.index(0).data(SessionListModel::IsTileRole).toBool());
	model.setTileIds({});
	QVERIFY(!model.index(0).data(SessionListModel::IsTileRole).toBool());

	// The flags survive a new list.
	model.setSessions({session(u"a"_s, 1), session(u"b"_s, 2)});
	QVERIFY(model.index(1).data(SessionListModel::IsCurrentRole).toBool());
}

void TstSessionList::directoryLoadsAndFollowsFrames()
{
	FakeBackend fake;
	fake.onRequest = [&fake](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray{infoJson(u"s1"_s, 1, true)}}});
		}
		else if(op == u"list_history"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray{infoJson(u"s1"_s, 1, true), infoJson(u"old"_s, 0, false)}}});
		}
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();

	QTRY_COMPARE(directory.live().count(), 1);
	QTRY_COMPARE(directory.history().count(), 1);
	QCOMPARE(ids(directory.history()), (QStringList{u"old"_s}));
	QVERIFY(directory.find(u"s1"_s) != nullptr);

	fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{infoJson(u"s1"_s, 1, true), infoJson(u"s2"_s, 2, true)}}});
	QTRY_COMPARE(directory.live().count(), 2);
	QCOMPARE(ids(directory.live()), (QStringList{u"s2"_s, u"s1"_s}));
	QCOMPARE(directory.liveSessions().size(), 2);
}

void TstSessionList::directoryHistoryHidesLiveSessions()
{
	FakeBackend fake;
	QJsonArray history{infoJson(u"s1"_s, 1, false), infoJson(u"old"_s, 0, false)};
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray()}});
		}
		else if(op == u"list_history"_s)
		{
			fake.respond(request, {{u"sessions"_s, history}});
		}
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();
	QTRY_COMPARE(directory.history().count(), 2);

	// A session going live leaves the history at once; going back shows after the refetch.
	fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{infoJson(u"s1"_s, 1, true)}}});
	QTRY_COMPARE(directory.history().count(), 1);
	fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray()}});
	QTRY_COMPARE_WITH_TIMEOUT(directory.history().count(), 2, RefetchTimeoutMs);
}

void TstSessionList::directoryRefreshesHistoryAtOnceWhenALiveSessionCloses()
{
	FakeBackend fake;
	QJsonArray live{infoJson(u"s1"_s, 1, true), infoJson(u"s2"_s, 2, true)};
	QJsonArray history{infoJson(u"old"_s, 0, false)};
	qsizetype historyRequests = 0;
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, live}});
		}
		else if(op == u"list_history"_s)
		{
			++historyRequests;
			fake.respond(request, {{u"sessions"_s, history}});
		}
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();
	QTRY_COMPARE(directory.live().count(), 2);
	QTRY_COMPARE(directory.history().count(), 1);

	// s2 closes: the history is asked for at once and shows it.
	history = QJsonArray{infoJson(u"s2"_s, 2, false), infoJson(u"old"_s, 0, false)};
	fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{infoJson(u"s1"_s, 1, true)}}});
	QTRY_COMPARE_WITH_TIMEOUT(directory.history().count(), 2, BeforeDebounceMs);

	// history_changed also asks at once.
	const qsizetype requestsBeforeChange = historyRequests;
	fake.send({{u"kind"_s, u"history_changed"_s}});
	QTRY_VERIFY_WITH_TIMEOUT(historyRequests > requestsBeforeChange, BeforeDebounceMs);
}

void TstSessionList::directoryHistoryDebounceIsNotPostponedByLaterFrames()
{
	FakeBackend fake;
	qsizetype historyRequests = 0;
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray{infoJson(u"s1"_s, 1, true)}}});
		}
		else if(op == u"list_history"_s)
		{
			++historyRequests;
			fake.respond(request, {{u"sessions"_s, QJsonArray()}});
		}
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();
	QTRY_COMPARE(directory.live().count(), 1);
	QTRY_VERIFY(historyRequests > 0);
	const qsizetype requestsBefore = historyRequests;

	// A debounced history refresh is not postponed by later status frames or duplicate requests.
	const QJsonObject runningFrame{{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{sessionInfoJson(u"s1"_s, {.title = u"T s1"_s, .createdAt = 1, .state = u"running"_s, .live = true})}}};
	const QJsonObject idleFrame{{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{infoJson(u"s1"_s, 1, true)}}};
	directory.refreshHistory(false);
	fake.send(runningFrame);
	QTest::qWait(DebounceWaitMs);
	fake.send(idleFrame);
	directory.refreshHistory(false);
	QTRY_VERIFY_WITH_TIMEOUT(historyRequests > requestsBefore, OneDebounceMs);
}

void TstSessionList::watchAllIsSentAgainAfterAReconnect()
{
	FakeBackend fake;
	fake.onRequest = [&fake](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s || op == u"list_history"_s || op == u"watch_all"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray()}});
		}
	};
	const auto requestsOf = [&fake](const QString& op) {
		QList<QJsonObject> found;
		for(const QJsonObject& request : fake.requests())
		{
			if(request.value(u"op"_s).toString() == op)
			{
				found.append(request);
			}
		}
		return found;
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();
	QTRY_COMPARE(backend.state(), Backend::State::Connected);

	QVERIFY(await(directory.setWatchAll(true)).value().has_value());
	fake.socket()->close();

	QTRY_COMPARE_WITH_TIMEOUT(requestsOf(u"watch_all"_s).size(), 2, ReconnectTimeoutMs);
	QVERIFY(requestsOf(u"watch_all"_s).last().value(u"enabled"_s).toBool());

	// Switched off, nothing is sent after the next reconnect.
	QVERIFY(await(directory.setWatchAll(false)).value().has_value());
	const qsizetype listsBefore = requestsOf(u"list_sessions"_s).size();
	fake.socket()->close();
	QTRY_COMPARE_WITH_TIMEOUT(requestsOf(u"list_sessions"_s).size(), listsBefore + 1, ReconnectTimeoutMs);
	QCOMPARE(requestsOf(u"watch_all"_s).size(), 3);
	backend.shutdown();
}

void TstSessionList::connectionKnowsWhetherTheBackendIsLocal()
{
	const auto remote = [](const QString& url) { return Backend::Source(Backend::Mode::Remote{{QUrl(url), u"t"_s}}); };
	QVERIFY(workspace::Connection(Backend::Source(Backend::Mode::Mock{}), u"/work"_s).isLocal());
	QVERIFY(workspace::Connection(remote(u"ws://127.0.0.1:4000/"_s), u"/work"_s).isLocal());
	QVERIFY(workspace::Connection(remote(u"ws://localhost:4000/"_s), u"/work"_s).isLocal());
	QVERIFY(workspace::Connection(remote(u"ws://[::1]:4000/"_s), u"/work"_s).isLocal());
	QVERIFY(!workspace::Connection(remote(u"ws://remote.test:4000/"_s), u"/work"_s).isLocal());
}

void TstSessionList::configLoadsAgentsModelsAndMcp()
{
	FakeBackend fake;
	fake.onRequest = [&fake](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"get_config"_s)
		{
			const QJsonObject config{
				{u"default_agent"_s, u"build"_s},
				{u"agents"_s, QJsonArray{QJsonObject{{u"name"_s, u"build"_s}, {u"description"_s, u"Builds"_s}}}},
				{u"models"_s,
			     QJsonArray{QJsonObject{{u"provider"_s, u"p"_s},
			                            {u"provider_name"_s, u"P"_s},
			                            {u"id"_s, u"m"_s},
			                            {u"name"_s, u"M"_s},
			                            {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}}}},
				{u"commands"_s, QJsonArray{QJsonObject{{u"name"_s, u"review"_s}, {u"description"_s, u"Review"_s}, {u"source"_s, u"config"_s}}}},
			};
			fake.respond(request, {{u"config"_s, config}});
		}
		else if(op == u"mcp_status"_s)
		{
			fake.respond(request,
			             {{u"servers"_s,
			               QJsonArray{QJsonObject{{u"name"_s, u"fs"_s}, {u"status"_s, u"connected"_s}, {u"tools"_s, QJsonArray{u"fs_read"_s}}}}}});
		}
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	BackendConfig config(connection);
	backend.start();

	QTRY_COMPARE(config.agents().size(), 1);
	QCOMPARE(config.defaultAgent(), u"build"_s);
	QCOMPARE(config.models().first().toMap().value(u"id"_s).toString(), u"m"_s);
	QCOMPARE(config.commands().first().toMap().value(u"source"_s).toString(), u"config"_s);
	QCOMPARE(config.variantsOf(u"p"_s, u"m"_s), (QStringList{u"low"_s, u"high"_s}));
	QVERIFY(config.variantsOf(u"p"_s, u"unknown"_s).isEmpty());
	QTRY_COMPARE(config.mcpServers().size(), 1);
	QCOMPARE(config.mcpServers().first().toMap().value(u"status"_s).toString(), u"connected"_s);
}

void TstSessionList::liveOrderSortsRunningSessionsAndPlacesNewSessionsFirst()
{
	SessionListModel model;
	model.setSessions({session(u"a"_s, 1), session(u"b"_s, 2), session(u"c"_s, 3), stored(u"old"_s, 10, 99)});
	QCOMPARE(ids(model), (QStringList{u"c"_s, u"b"_s, u"a"_s, u"old"_s}));

	model.setLiveOrder({u"a"_s, u"c"_s, u"b"_s});
	QCOMPARE(ids(model), (QStringList{u"a"_s, u"c"_s, u"b"_s, u"old"_s}));

	// Newly created unordered live sessions appear before custom-ordered rows (newest first).
	model.setSessions({session(u"a"_s, 1), session(u"b"_s, 2), session(u"c"_s, 3), session(u"d"_s, 4), session(u"e"_s, 5), stored(u"old"_s, 10, 99)});
	QCOMPARE(ids(model), (QStringList{u"e"_s, u"d"_s, u"a"_s, u"c"_s, u"b"_s, u"old"_s}));

	// Unchanged normalized order skips rebuild.
	QSignalSpy moved(&model, &QAbstractItemModel::rowsMoved);
	QSignalSpy reset(&model, &QAbstractItemModel::modelReset);
	model.setLiveOrder({u"a"_s, QString(), u"c"_s, u"b"_s, u"a"_s});
	QCOMPARE(moved.count(), 0);
	QCOMPARE(reset.count(), 0);
	QCOMPARE(ids(model), (QStringList{u"e"_s, u"d"_s, u"a"_s, u"c"_s, u"b"_s, u"old"_s}));

	model.setLiveOrder({});
	QCOMPARE(ids(model), (QStringList{u"e"_s, u"d"_s, u"c"_s, u"b"_s, u"a"_s, u"old"_s}));
}

void TstSessionList::historyFiltersCwdResolvesLiveCreatorsDebouncesAndDropsStale()
{
	SessionListModel model;
	proto::SessionInfo liveCreator = session(u"ses_live_parent"_s, 10);
	liveCreator.name = u"Planner"_s;
	proto::SessionInfo childA = stored(u"ses_child_a"_s, 2, 20);
	childA.cwd = u"/work/a"_s;
	childA.parent = u"ses_live_parent"_s;
	proto::SessionInfo childB = stored(u"ses_child_b"_s, 1, 10);
	childB.cwd = u"/work/b"_s;
	childB.parent = u"ses_live_parent"_s;
	model.setKnownSessions({liveCreator});
	model.setSessions({childA, childB});
	QCOMPARE(model.get(u"ses_child_a"_s).value(u"creatorName"_s).toString(), u"Planner"_s);
	model.setCwdFilter(u"/work/a"_s);
	QCOMPARE(ids(model), (QStringList{u"ses_child_a"_s}));
	model.setCwdFilter({});
	QCOMPARE(ids(model), (QStringList{u"ses_child_a"_s, u"ses_child_b"_s}));

	FakeBackend fake;
	QList<QJsonObject> historyRequests;
	QList<QJsonObject> heldHistoryRequests;
	bool holdHistory = false;
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			QJsonObject parentJson = sessionInfoJson(u"ses_live_parent"_s, {.name = u"Planner"_s, .createdAt = 10, .live = true});
			fake.respond(request, {{u"sessions"_s, QJsonArray{parentJson}}});
		}
		else if(op == u"list_history"_s)
		{
			historyRequests.append(request);
			if(holdHistory)
			{
				heldHistoryRequests.append(request);
				return;
			}
			QJsonObject histChild = sessionInfoJson(u"ses_hist_child"_s, {.title = u"Child task"_s, .cwd = u"/work/a"_s, .createdAt = 5, .live = false, .parent = u"ses_live_parent"_s});
			const QString reqCwd = request.value(u"cwd"_s).toString();
			const QString reqCreator = request.value(u"creator"_s).toString();
			const QString reqQuery = request.value(u"query"_s).toString();
			QJsonArray sessions;
			const bool matchesCwd = reqCwd.isEmpty() || reqCwd == u"/work/a"_s;
			const bool matchesCreator = reqCreator.isEmpty() || reqCreator == u"ses_live_parent"_s;
			const bool matchesQuery = reqQuery.isEmpty() || u"Child task ses_hist_child /work/a"_s.contains(reqQuery, Qt::CaseInsensitive);
			if(matchesCwd && matchesCreator && matchesQuery)
			{
				sessions.append(histChild);
			}
			fake.respond(request, {{u"sessions"_s, sessions}, {u"total"_s, int(sessions.size())}});
		}
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work/a"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();
	QTRY_COMPARE(directory.history().count(), 1);
	QCOMPARE(directory.history().data(directory.history().index(0), SessionListModel::CreatorNameRole).toString(), u"Planner"_s);

	// Hold an outdated request, issue a newer filter request, then deliver the stale response first.
	holdHistory = true;
	directory.setHistoryQuery(u"old"_s);
	QTRY_COMPARE(heldHistoryRequests.size(), 1);
	const QJsonObject staleRequest = heldHistoryRequests.takeFirst();
	holdHistory = false;
	directory.setHistoryFilter(u"/work/a"_s, SessionListModel::CreatorFilter::UserCreated, {}, true);
	QTRY_COMPARE(historyRequests.size(), 4);
	QCOMPARE(historyRequests.last().value(u"cwd"_s).toString(), u"/work/a"_s);
	QCOMPARE(historyRequests.last().value(u"creator"_s).toString(), u"user"_s);
	QCOMPARE(historyRequests.last().value(u"query"_s).toString(), u"old"_s);

	QTRY_COMPARE(directory.history().count(), 0);
	// Responding to the stale request afterwards must not overwrite the newer empty/user-created result.
	QJsonObject staleChild = sessionInfoJson(u"ses_stale"_s, {.title = u"Stale"_s, .cwd = u"/work/a"_s, .createdAt = 1, .live = false});
	fake.respond(staleRequest, {{u"sessions"_s, QJsonArray{staleChild}}});
	QTest::qWait(50);
	QCOMPARE(directory.history().count(), 0);
}

void TstSessionList::pinnedSessionsSortFirstByPinnedAtAndExposePinnedRoles()
{
	SessionListModel live;
	proto::SessionInfo a = session(u"a"_s, 10);
	a.pinnedAt = 100;
	proto::SessionInfo b = session(u"b"_s, 20);
	b.pinnedAt = 200;
	proto::SessionInfo c = session(u"c"_s, 30);
	live.setSessions({a, b, c});
	QCOMPARE(ids(live), (QStringList{u"b"_s, u"a"_s, u"c"_s}));
	QCOMPARE(live.pinnedCount(), 2);
	QVERIFY(live.isPinnedAt(0));
	QVERIFY(live.isPinnedAt(1));
	QVERIFY(!live.isPinnedAt(2));
	QVERIFY(live.index(0).data(SessionListModel::PinnedRole).toBool());
	QCOMPARE(live.index(0).data(SessionListModel::PinnedAtRole).toLongLong(), qint64(200));
	QVERIFY(!live.index(2).data(SessionListModel::PinnedRole).toBool());
	QCOMPARE(live.index(2).data(SessionListModel::PinnedAtRole).toLongLong(), qint64(0));

	// Even if liveOrder places an unpinned session before pinned ones, pinned sessions stay ahead.
	live.setLiveOrder({u"c"_s, u"a"_s, u"b"_s});
	QCOMPARE(ids(live), (QStringList{u"a"_s, u"b"_s, u"c"_s}));

	SessionListModel history;
	proto::SessionInfo hOldPinned = stored(u"h_old_pinned"_s, 1, 10);
	hOldPinned.pinnedAt = 500;
	proto::SessionInfo hNewPinned = stored(u"h_new_pinned"_s, 2, 20);
	hNewPinned.pinnedAt = 900;
	proto::SessionInfo hNewestUnpinned = stored(u"h_unpinned"_s, 3, 9999);
	history.setSessions({hOldPinned, hNewPinned, hNewestUnpinned});
	QCOMPARE(ids(history), (QStringList{u"h_new_pinned"_s, u"h_old_pinned"_s, u"h_unpinned"_s}));
	QCOMPARE(history.pinnedCount(), 2);
}

void TstSessionList::pagedHistoryModelRequestsPagesAndDropsStale()
{
	SessionListModel paged;
	QSignalSpy pageSpy(&paged, &SessionListModel::pageNeeded);
	paged.resetPaged(120, 50);
	QCOMPARE(paged.count(), 120);
	QCOMPARE(paged.index(55).data(SessionListModel::IsLoadedRole).toBool(), false);
	QCOMPARE(paged.index(55).data(SessionListModel::DisplayTitleRole).toString(), QString());
	// data() must not emit pageNeeded synchronously; repeated probes on the same page deduplicate.
	QCOMPARE(pageSpy.count(), 0);
	QVERIFY(!paged.index(60).data(SessionListModel::IsLoadedRole).toBool());
	QCoreApplication::processEvents();
	QCOMPARE(pageSpy.count(), 1);
	QCOMPARE(pageSpy.first().first().toInt(), 1);

	QList<proto::SessionInfo> page1;
	for(int i = 0; i < 50; ++i)
	{
		page1.append(stored(u"h_%1"_s.arg(50 + i), 1000 - (50 + i)));
	}
	paged.setPage(1, page1, 120);
	QVERIFY(paged.index(55).data(SessionListModel::IsLoadedRole).toBool());
	QCOMPARE(paged.index(55).data(SessionListModel::SessionIdRole).toString(), u"h_55"_s);

	proto::SessionInfo updated = page1.at(5);
	updated.title = u"Renamed 55"_s;
	QVERIFY(paged.updatePagedSession(updated));
	QCOMPARE(paged.index(55).data(SessionListModel::DisplayTitleRole).toString(), u"Renamed 55"_s);
	QVERIFY(paged.removePagedSession(u"h_55"_s));
	QCOMPARE(paged.count(), 119);
	QCOMPARE(paged.indexOf(u"h_55"_s), -1);

	// In paged mode, updatePagedSession updates in-place without local filtering/rebuild even when fully loaded,
	// and refreshPaged updates page 0 without modelReset while turning later pages back to placeholders.
	SessionListModel fullPaged;
	QSignalSpy fullResetSpy(&fullPaged, &QAbstractItemModel::modelReset);
	QSignalSpy fullInvalidatedSpy(&fullPaged, &SessionListModel::pageInvalidated);
	fullPaged.resetPaged(3, 2);
	fullPaged.setFilter(u"match"_s);
	fullPaged.setPage(0, {stored(u"p_0"_s, 30), stored(u"p_1"_s, 20)}, 3);
	fullPaged.setPage(1, {stored(u"p_2"_s, 10)}, 3);
	QCOMPARE(fullResetSpy.count(), 1);
	proto::SessionInfo p0Updated = stored(u"p_0"_s, 30);
	p0Updated.title = u"Updated title"_s;
	QVERIFY(fullPaged.updatePagedSession(p0Updated));
	QCOMPARE(fullPaged.count(), 3);
	QCOMPARE(fullPaged.index(0).data(SessionListModel::DisplayTitleRole).toString(), u"Updated title"_s);
	fullPaged.refreshPaged({stored(u"p_new"_s, 40), stored(u"p_0"_s, 30)}, 4);
	QCOMPARE(fullResetSpy.count(), 1);
	QCOMPARE(fullPaged.count(), 4);
	QCOMPARE(fullPaged.index(0).data(SessionListModel::SessionIdRole).toString(), u"p_new"_s);
	QVERIFY(!fullPaged.index(2).data(SessionListModel::IsLoadedRole).toBool());
	QCOMPARE(fullInvalidatedSpy.count(), 1);
	QCOMPARE(fullInvalidatedSpy.first().first().toInt(), 1);
	fullInvalidatedSpy.clear();
	QVERIFY(fullPaged.removePagedSession(u"p_new"_s));
	QCOMPARE(fullPaged.count(), 3);
	QVERIFY(fullInvalidatedSpy.count() >= 1);
	QCOMPARE(fullInvalidatedSpy.first().first().toInt(), 0);

	// SessionDirectory requests page 0 with exclude_live: true, limit: 50, and loads page 1 on demand.
	FakeBackend fake;
	QList<QJsonObject> historyRequests;
	QList<QJsonObject> heldPageRequests;
	bool holdPageOne = false;
	QJsonArray allHistory;
	for(int i = 0; i < 65; ++i)
	{
		allHistory.append(infoJson(u"item_%1"_s.arg(i), 500 - i, false));
	}
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray{infoJson(u"live_0"_s, 999, true)}}});
		}
		else if(op == u"list_history"_s)
		{
			historyRequests.append(request);
			const int offset = request.value(u"offset"_s).toInt(0);
			const int limit = request.value(u"limit"_s).toInt(50);
			if(holdPageOne && offset > 0)
			{
				heldPageRequests.append(request);
				return;
			}
			const QString query = request.value(u"query"_s).toString();
			QJsonArray slice;
			int total = 0;
			for(const QJsonValue& v : allHistory)
			{
				const QJsonObject obj = v.toObject();
				if(!query.isEmpty() && !obj.value(u"id"_s).toString().contains(query))
				{
					continue;
				}
				if(total >= offset && slice.size() < limit)
				{
					slice.append(obj);
				}
				++total;
			}
			// Simulate an old server ignoring exclude_live on page 0 only by prepending a live session if query == "old_server".
			if(offset == 0 && query == u"old_server"_s)
			{
				QJsonArray mixed;
				mixed.append(infoJson(u"live_0"_s, 999, true));
				mixed.append(infoJson(u"item_0"_s, 500, false));
				fake.respond(request, {{u"sessions"_s, mixed}, {u"total"_s, 2}});
				return;
			}
			fake.respond(request, {{u"sessions"_s, slice}, {u"total"_s, total}});
		}
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();
	QTRY_COMPARE(directory.history().count(), 65);
	QCOMPARE(historyRequests.first().value(u"limit"_s).toInt(), 50);
	QCOMPARE(historyRequests.first().value(u"exclude_live"_s).toBool(), true);
	QVERIFY(directory.history().index(0).data(SessionListModel::IsLoadedRole).toBool());
	QVERIFY(!directory.history().index(55).data(SessionListModel::IsLoadedRole).toBool());
	QTRY_COMPARE(directory.choices().count(), 66);

	// Normal refresh preserves row 0..49 updates via refreshPaged without modelReset.
	QSignalSpy historyResetSpy(&directory.history(), &QAbstractItemModel::modelReset);
	QSignalSpy historyUpdatedSpy(&directory, &SessionDirectory::historyUpdated);
	const qsizetype requestsBeforeRefresh = historyRequests.size();
	directory.refreshHistory(true);
	QTRY_VERIFY(historyRequests.size() >= requestsBeforeRefresh + 2);
	QTRY_VERIFY(historyUpdatedSpy.count() >= 1);
	QCOMPARE(historyResetSpy.count(), 0);
	// Trigger page 1 load while held, then switch filter so the stale page 1 response is dropped.
	holdPageOne = true;
	QVERIFY(!directory.history().index(55).data(SessionListModel::IsLoadedRole).toBool());
	QTRY_COMPARE(heldPageRequests.size(), 1);
	QCOMPARE(heldPageRequests.first().value(u"offset"_s).toInt(), 50);
	const QJsonObject stalePageReq = heldPageRequests.takeFirst();
	holdPageOne = false;
	directory.setHistoryQuery(u"item_1"_s);
	QTRY_COMPARE(directory.history().count(), 11); // item_1, item_10..item_19
	fake.respond(stalePageReq, {{u"sessions"_s, QJsonArray{infoJson(u"item_50"_s, 1, false)}}, {u"total"_s, 65}});
	QTest::qWait(40);
	QCOMPARE(directory.history().count(), 11);
	QCOMPARE(directory.history().index(0).data(SessionListModel::SessionIdRole).toString(), u"item_1"_s);
	QCOMPARE(directory.choices().count(), 66);

	// Old server returning a live session despite exclude_live=true is filtered out without crashing.
	directory.setHistoryQuery(u"old_server"_s);
	QTRY_COMPARE(historyRequests.last().value(u"query"_s).toString(), u"old_server"_s);
	QTRY_COMPARE(directory.history().count(), 1);
	QCOMPARE(ids(directory.history()), (QStringList{u"item_0"_s}));
}

void TstSessionList::pagedSparseStorageAndLruEviction()
{
	constexpr int HugeTotal = 100'000'000;
	constexpr int PageSize = 50;
	const auto makePage = [](int page) {
		QList<proto::SessionInfo> items;
		items.reserve(PageSize);
		for(int i = 0; i < PageSize; ++i)
		{
			const int globalIdx = page * PageSize + i;
			items.append(stored(u"s_%1_%2"_s.arg(page).arg(i), 1000000 - globalIdx));
		}
		return items;
	};

	SessionListModel model;
	QSignalSpy inserted(&model, &QAbstractItemModel::rowsInserted);
	QSignalSpy removed(&model, &QAbstractItemModel::rowsRemoved);
	QSignalSpy invalidated(&model, &SessionListModel::pageInvalidated);
	QSignalSpy needed(&model, &SessionListModel::pageNeeded);

	model.resetPaged(HugeTotal, PageSize, 3);
	QCOMPARE(model.count(), HugeTotal);
	QCOMPARE(model.rowCount(), HugeTotal);
	QCOMPARE(model.maxCachedPages(), 3);
	QCOMPARE(model.cachedPageCount(), 0);

	model.setPage(0, makePage(0), HugeTotal);
	model.setPage(1, makePage(1), HugeTotal);
	model.setPage(2, makePage(2), HugeTotal);
	QCOMPARE(model.cachedPageCount(), 3);
	QCOMPARE(invalidated.count(), 0);

	// Touch page 0 so page 1 becomes the least recently used page.
	QCOMPARE(model.index(5).data(SessionListModel::SessionIdRole).toString(), u"s_0_5"_s);

	// Loading page 3 evicts page 1 without any rowsRemoved/rowsInserted jumps.
	model.setPage(3, makePage(3), HugeTotal);
	QCOMPARE(model.cachedPageCount(), 3);
	QCOMPARE(invalidated.count(), 1);
	QCOMPARE(invalidated.last().first().toInt(), 1);
	QVERIFY(model.index(5).data(SessionListModel::IsLoadedRole).toBool());
	QVERIFY(!model.index(55).data(SessionListModel::IsLoadedRole).toBool());
	QCoreApplication::processEvents();
	QCOMPARE(needed.count(), 1);
	QCOMPARE(needed.last().first().toInt(), 1);

	// Loading page 4 evicts page 2.
	model.setPage(4, makePage(4), HugeTotal);
	QCOMPARE(model.cachedPageCount(), 3);
	QCOMPARE(invalidated.count(), 2);
	QCOMPARE(invalidated.last().first().toInt(), 2);
	QCOMPARE(model.cachedPagedSessions().size(), 150);
	QCOMPARE(model.indexOf(u"s_1_0"_s), -1);
	QCOMPARE(model.indexOf(u"s_2_0"_s), -1);
	QVERIFY(!model.contains(u"s_2_0"_s));
	QCOMPARE(removed.count(), 0);
	QCOMPARE(inserted.count(), 0);

	// Lowering maxCachedPages clamps at 2 and evicts excess pages cleanly.
	model.setMaxCachedPages(1);
	QCOMPARE(model.maxCachedPages(), 2);
	QCOMPARE(model.cachedPageCount(), 2);
	QCOMPARE(invalidated.count(), 3);
	QCOMPARE(removed.count(), 0);
	QCOMPARE(inserted.count(), 0);
}

void TstSessionList::refreshPagedAvoidsCollapseAndPreservesLaterPages()
{
	constexpr int PageSize = 50;
	QList<proto::SessionInfo> page0;
	QList<proto::SessionInfo> page1;
	for(int i = 0; i < PageSize; ++i)
	{
		page0.append(stored(u"h_%1"_s.arg(i), 1000 - i));
		page1.append(stored(u"h_%1"_s.arg(50 + i), 1000 - (50 + i)));
	}

	SessionListModel model;
	model.resetPaged(120, PageSize);
	model.setPage(0, page0, 120);
	model.setPage(1, page1, 120);

	QSignalSpy inserted(&model, &QAbstractItemModel::rowsInserted);
	QSignalSpy removed(&model, &QAbstractItemModel::rowsRemoved);
	QSignalSpy changed(&model, &QAbstractItemModel::dataChanged);
	QSignalSpy invalidated(&model, &SessionListModel::pageInvalidated);

	// Case A: page 0 IDs and total unchanged (only one title changed) -> fast path preserves page 1.
	QList<proto::SessionInfo> updatedPage0 = page0;
	updatedPage0[3].title = u"Updated 3"_s;
	QVERIFY(!model.refreshPaged(updatedPage0, 120));
	QCOMPARE(removed.count(), 0);
	QCOMPARE(inserted.count(), 0);
	QCOMPARE(invalidated.count(), 0);
	QCOMPARE(changed.count(), 1);
	QCOMPARE(model.index(3).data(SessionListModel::DisplayTitleRole).toString(), u"Updated 3"_s);
	QVERIFY(model.index(55).data(SessionListModel::IsLoadedRole).toBool());

	// Case B: new session prepended on top (total 120 -> 121) -> zero rowsRemoved, tail +1 insert, page 1 turns to placeholders.
	inserted.clear();
	removed.clear();
	changed.clear();
	invalidated.clear();
	QList<proto::SessionInfo> prependedPage0;
	prependedPage0.append(stored(u"new_top"_s, 2000));
	for(int i = 0; i < PageSize - 1; ++i)
	{
		prependedPage0.append(updatedPage0.at(i));
	}
	QVERIFY(model.refreshPaged(prependedPage0, 121));
	QCOMPARE(removed.count(), 0);
	QCOMPARE(inserted.count(), 1);
	QCOMPARE(inserted.first().at(1).toInt(), 120);
	QCOMPARE(inserted.first().at(2).toInt(), 120);
	QCOMPARE(model.count(), 121);
	QCOMPARE(model.index(0).data(SessionListModel::SessionIdRole).toString(), u"new_top"_s);
	QCOMPARE(model.index(1).data(SessionListModel::SessionIdRole).toString(), u"h_0"_s);
	QVERIFY(!model.index(55).data(SessionListModel::IsLoadedRole).toBool());
	QCOMPARE(invalidated.count(), 1);
	QCOMPARE(invalidated.first().first().toInt(), 1);
}

void TstSessionList::directoryPagedMemoryRemainsBoundedAcrossManyPages()
{
	FakeBackend fake;
	QList<QJsonObject> historyRequests;
	QJsonArray allHistory;
	for(int i = 0; i < 600; ++i)
	{
		allHistory.append(infoJson(u"item_%1"_s.arg(i), 10000 - i, false));
	}
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray{infoJson(u"live_0"_s, 99999, true)}}});
		}
		else if(op == u"list_history"_s)
		{
			historyRequests.append(request);
			const int offset = request.value(u"offset"_s).toInt(0);
			const int limit = request.value(u"limit"_s).toInt(SessionDirectory::HistoryPageSize);
			QJsonArray slice;
			for(int i = offset; i < allHistory.size() && slice.size() < limit; ++i)
			{
				slice.append(allHistory.at(i));
			}
			fake.respond(request, {{u"sessions"_s, slice}, {u"total"_s, int(allHistory.size())}});
		}
	};

	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();

	QTRY_COMPARE(directory.history().count(), 600);
	QTRY_VERIFY(directory.choices().count() >= 200);
	QCOMPARE(directory.history().maxCachedPages(), SessionListModel::DefaultMaxCachedPages);

	// Load pages 1..11 sequentially (12 pages total > DefaultMaxCachedPages = 6).
	for(int page = 1; page < 12; ++page)
	{
		const int probeRow = page * SessionDirectory::HistoryPageSize + 5;
		QVERIFY(!directory.history().index(probeRow).data(SessionListModel::IsLoadedRole).toBool());
		QTRY_VERIFY(directory.history().index(probeRow).data(SessionListModel::IsLoadedRole).toBool());
	}

	QCOMPARE(directory.history().cachedPageCount(), SessionListModel::DefaultMaxCachedPages);
	QCOMPARE(directory.loadedHistoryPageCount(), SessionListModel::DefaultMaxCachedPages);
	constexpr int MaxKnownBound = 1 + SessionDirectory::HistoryLimit
	                            + SessionListModel::DefaultMaxCachedPages * SessionDirectory::HistoryPageSize;
	QVERIFY(directory.knownSessionCount() <= MaxKnownBound);
	QVERIFY(!directory.isHistoryPageLoaded(4));
	QVERIFY(directory.findAny(u"item_205"_s) == nullptr);

	// Revisiting evicted page 4 triggers a new list_history request at offset 200.
	const qsizetype requestsBeforeRevisit = historyRequests.size();
	QVERIFY(!directory.history().index(205).data(SessionListModel::IsLoadedRole).toBool());
	QTRY_VERIFY(directory.history().index(205).data(SessionListModel::IsLoadedRole).toBool());
	bool sawOffset200 = false;
	for(qsizetype i = requestsBeforeRevisit; i < historyRequests.size(); ++i)
	{
		if(historyRequests.at(i).value(u"offset"_s).toInt() == 200
		   && historyRequests.at(i).value(u"limit"_s).toInt() == SessionDirectory::HistoryPageSize)
		{
			sawOffset200 = true;
			break;
		}
	}
	QVERIFY(sawOffset200);
	QVERIFY(directory.findAny(u"item_205"_s) != nullptr);
	QCOMPARE(directory.history().cachedPageCount(), SessionListModel::DefaultMaxCachedPages);
	QCOMPARE(directory.loadedHistoryPageCount(), SessionListModel::DefaultMaxCachedPages);
	QVERIFY(directory.knownSessionCount() <= MaxKnownBound);
}

void TstSessionList::sortsHistoryByClosedAtWithUpdatedAtFallbackAndIdDescTieBreak()
{
	SessionListModel history;
	proto::SessionInfo closedLater = stored(u"ses_a"_s, 1, 100);
	closedLater.closedAt = 500;
	proto::SessionInfo updatedHigherButClosedEarlier = stored(u"ses_b"_s, 2, 900);
	updatedHigherButClosedEarlier.closedAt = 400;
	proto::SessionInfo noClosedAt = stored(u"ses_c"_s, 3, 450); // falls back to updatedAt = 450
	proto::SessionInfo tieLowId = stored(u"ses_d"_s, 4, 300);
	tieLowId.closedAt = 350;
	proto::SessionInfo tieHighId = stored(u"ses_e"_s, 5, 300);
	tieHighId.closedAt = 350;
	proto::SessionInfo pinnedOld = stored(u"ses_p"_s, 6, 10);
	pinnedOld.closedAt = 10;
	pinnedOld.pinnedAt = 1000;

	history.setSessions({tieLowId, updatedHigherButClosedEarlier, noClosedAt, closedLater, pinnedOld, tieHighId});
	QCOMPARE(ids(history), (QStringList{u"ses_p"_s, u"ses_a"_s, u"ses_c"_s, u"ses_b"_s, u"ses_e"_s, u"ses_d"_s}));
}

void TstSessionList::incrementalHistoryChangedUpdatesAtTopWithoutExtraRpcOrClearingLaterPages()
{
	FakeBackend fake;
	QList<QJsonObject> historyRequests;
	QJsonArray allHistory;
	for(int i = 0; i < 100; ++i)
	{
		allHistory.append(sessionInfoJson(u"item_%1"_s.arg(i, 3, 10, u'0'), {.title = u"Item %1"_s.arg(i), .cwd = u"/work/main"_s, .createdAt = 1000 - i, .live = false, .closedAt = 2000 - i}));
	}
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray()}});
		}
		else if(op == u"list_history"_s)
		{
			historyRequests.append(request);
			const int offset = request.value(u"offset"_s).toInt(0);
			const int limit = request.value(u"limit"_s).toInt(SessionDirectory::HistoryPageSize);
			const QString query = request.value(u"query"_s).toString();
			QJsonArray slice;
			int total = 0;
			for(const QJsonValue& v : allHistory)
			{
				const QJsonObject obj = v.toObject();
				if(!query.isEmpty() && !obj.value(u"title"_s).toString().contains(query, Qt::CaseInsensitive))
				{
					continue;
				}
				if(total >= offset && slice.size() < limit)
				{
					slice.append(obj);
				}
				++total;
			}
			fake.respond(request, {{u"sessions"_s, slice}, {u"total"_s, total}});
		}
	};

	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work/main"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();

	QTRY_COMPARE(directory.history().count(), 100);
	// Load page 1 as well so both page 0 and page 1 are cached.
	QVERIFY(!directory.history().index(55).data(SessionListModel::IsLoadedRole).toBool());
	QTRY_VERIFY(directory.history().index(55).data(SessionListModel::IsLoadedRole).toBool());
	QCOMPARE(directory.history().cachedPageCount(), 2);
	QCOMPARE(directory.history().index(55).data(SessionListModel::SessionIdRole).toString(), u"item_055"_s);

	const qsizetype requestsBeforeIncremental = historyRequests.size();
	QSignalSpy historyResetSpy(&directory.history(), &QAbstractItemModel::modelReset);
	QSignalSpy invalidatedSpy(&directory.history(), &SessionListModel::pageInvalidated);
	QSignalSpy invalidationSignalSpy(&directory, &SessionDirectory::historyInvalidated);

	// 1. Upserted inserts a new top session: shifts page 0 & page 1 smoothly without clearing page 1 or issuing RPCs.
	const QJsonObject newTop = sessionInfoJson(u"item_new"_s, {.title = u"Freshly closed"_s, .cwd = u"/work/main"_s, .createdAt = 500, .live = false, .closedAt = 5000});
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"upserted"_s}, {u"session"_s, newTop}}},
	           {u"total"_s, 101}});
	QTRY_COMPARE(directory.history().count(), 101);
	QCOMPARE(invalidationSignalSpy.count(), 1);
	QCOMPARE(directory.history().index(0).data(SessionListModel::SessionIdRole).toString(), u"item_new"_s);
	QCOMPARE(directory.history().index(1).data(SessionListModel::SessionIdRole).toString(), u"item_000"_s);
	QVERIFY(directory.history().index(55).data(SessionListModel::IsLoadedRole).toBool());
	QCOMPARE(directory.history().index(55).data(SessionListModel::SessionIdRole).toString(), u"item_054"_s);
	QCOMPARE(directory.history().cachedPageCount(), 2);
	QCOMPARE(invalidatedSpy.count(), 0);
	QCOMPARE(historyResetSpy.count(), 0);
	QVERIFY(directory.choices().contains(u"item_new"_s));

	// 2. Pinned moves an existing cached session from row 10 to row 0 without changing total.
	const QJsonObject pinnedRow = sessionInfoJson(u"item_009"_s, {.title = u"Item 9"_s, .cwd = u"/work/main"_s, .createdAt = 991, .live = false, .pinnedAt = 9000, .closedAt = 1991});
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"pinned"_s}, {u"session"_s, pinnedRow}}},
	           {u"total"_s, 101}});
	QTRY_COMPARE(directory.history().index(0).data(SessionListModel::SessionIdRole).toString(), u"item_009"_s);
	QCOMPARE(directory.history().count(), 101);
	QVERIFY(directory.history().isPinnedAt(0));
	QCOMPARE(directory.history().index(1).data(SessionListModel::SessionIdRole).toString(), u"item_new"_s);
	QCOMPARE(directory.history().cachedPageCount(), 2);

	// 3. Deleted removes a cached row cleanly and applies authoritative total = 100 (fitting in 2 cached pages).
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"deleted"_s}, {u"session_id"_s, u"item_009"_s}}},
	           {u"total"_s, 100}});
	QTRY_COMPARE(directory.history().count(), 100);
	QCOMPARE(directory.history().indexOf(u"item_009"_s), -1);
	QVERIFY(!directory.choices().contains(u"item_009"_s));
	QCOMPARE(directory.history().index(0).data(SessionListModel::SessionIdRole).toString(), u"item_new"_s);

	// Wait slightly to verify 0 extra list_history RPCs were sent across all 3 incremental frames.
	QTest::qWait(50);
	QCOMPARE(historyRequests.size(), requestsBeforeIncremental);

	// 4. Filtered mode at top: ignores non-matching, inserts matching without leaking unfiltered total.
	directory.setHistoryQuery(u"Freshly"_s);
	QTRY_COMPARE(historyRequests.size(), requestsBeforeIncremental + 1);
	QTRY_COMPARE(directory.history().count(), 0);
	const qsizetype requestsAfterFilter = historyRequests.size();

	const QJsonObject nonMatching = sessionInfoJson(u"item_other"_s, {.title = u"Unrelated"_s, .cwd = u"/work/main"_s, .createdAt = 600, .live = false, .closedAt = 6000});
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"upserted"_s}, {u"session"_s, nonMatching}}},
	           {u"total"_s, 101}});
	QTest::qWait(30);
	QCOMPARE(directory.history().count(), 0);

	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"upserted"_s}, {u"session"_s, newTop}}},
	           {u"total"_s, 102}});
	QTRY_COMPARE(directory.history().count(), 1);
	QCOMPARE(directory.history().index(0).data(SessionListModel::SessionIdRole).toString(), u"item_new"_s);

	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"deleted"_s}, {u"session_id"_s, u"item_new"_s}}},
	           {u"total"_s, 101}});
	QTRY_COMPARE(directory.history().count(), 0);
	QTest::qWait(30);
	QCOMPARE(historyRequests.size(), requestsAfterFilter);
}

void TstSessionList::nonTopHistoryChangedPreservesVisibleRowsAndRefreshesPage0OnReturnToTop()
{
	FakeBackend fake;
	QList<QJsonObject> historyRequests;
	QList<QJsonObject> allHistory;
	for(int i = 0; i < 120; ++i)
	{
		allHistory.append(sessionInfoJson(u"item_%1"_s.arg(i, 3, 10, u'0'), {.title = u"Item %1"_s.arg(i), .cwd = u"/work"_s, .createdAt = 1000 - i, .live = false, .closedAt = 2000 - i}));
	}
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray()}});
		}
		else if(op == u"list_history"_s)
		{
			historyRequests.append(request);
			const int offset = request.value(u"offset"_s).toInt(0);
			const int limit = request.value(u"limit"_s).toInt(SessionDirectory::HistoryPageSize);
			QJsonArray slice;
			for(int i = offset; i < allHistory.size() && slice.size() < limit; ++i)
			{
				slice.append(allHistory.at(i));
			}
			fake.respond(request, {{u"sessions"_s, slice}, {u"total"_s, int(allHistory.size())}});
		}
	};

	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();

	QTRY_COMPARE(directory.history().count(), 120);
	QVERIFY(directory.isHistoryAtTop());
	QVERIFY(!directory.isHistoryStaleTop());

	// Scroll down to page 1 and mark history as not at top.
	QVERIFY(!directory.history().index(60).data(SessionListModel::IsLoadedRole).toBool());
	QTRY_VERIFY(directory.history().index(60).data(SessionListModel::IsLoadedRole).toBool());
	directory.setHistoryAtTop(false);
	QVERIFY(!directory.isHistoryAtTop());

	const qsizetype requestsBeforeNonTop = historyRequests.size();
	QSignalSpy rowsMovedSpy(&directory.history(), &QAbstractItemModel::rowsMoved);

	// Upserted while scrolled down: must NOT shift visible rows on page 1, updates total & marks staleTop.
	const QJsonObject newTop = sessionInfoJson(u"item_top"_s, {.title = u"New Top"_s, .cwd = u"/work"_s, .createdAt = 3000, .live = false, .closedAt = 3000});
	allHistory.prepend(newTop);
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"upserted"_s}, {u"session"_s, newTop}}},
	           {u"total"_s, 121}});
	QTRY_COMPARE(directory.history().count(), 121);
	QVERIFY(directory.isHistoryStaleTop());
	QCOMPARE(directory.history().index(0).data(SessionListModel::SessionIdRole).toString(), u"item_000"_s);
	QCOMPARE(directory.history().index(60).data(SessionListModel::SessionIdRole).toString(), u"item_060"_s);
	QCOMPARE(rowsMovedSpy.count(), 0);
	QVERIFY(directory.choices().contains(u"item_top"_s));

	// Deleted while scrolled down: shrinks trailing total without moving visible rows on page 1.
	allHistory.removeAt(1);
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"deleted"_s}, {u"session_id"_s, u"item_000"_s}}},
	           {u"total"_s, 120}});
	QTRY_COMPARE(directory.history().count(), 120);
	QCOMPARE(directory.history().index(60).data(SessionListModel::SessionIdRole).toString(), u"item_060"_s);
	QTest::qWait(50);
	QCOMPARE(historyRequests.size(), requestsBeforeNonTop);

	// Returning to top clears staleTop and silently refreshes page 0.
	directory.setHistoryAtTop(true);
	QVERIFY(!directory.isHistoryStaleTop());
	QTRY_COMPARE(historyRequests.size(), requestsBeforeNonTop + 1);
	QCOMPARE(historyRequests.last().value(u"offset"_s).toInt(), 0);
	QTRY_COMPARE(directory.history().index(0).data(SessionListModel::SessionIdRole).toString(), u"item_top"_s);
	QCOMPARE(directory.history().index(1).data(SessionListModel::SessionIdRole).toString(), u"item_001"_s);

	// Filter/query change clears staleTop.
	directory.setHistoryAtTop(false);
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"deleted"_s}, {u"session_id"_s, u"item_001"_s}}},
	           {u"total"_s, 119}});
	QTRY_VERIFY(directory.isHistoryStaleTop());
	directory.setHistoryFilter(u"/work"_s, SessionListModel::CreatorFilter::UserCreated, {}, false);
	QVERIFY(!directory.isHistoryStaleTop());
}

void TstSessionList::sessionsFrameResumeAndCloseCoordinateWithoutDuplicateHistoryRpc()
{
	FakeBackend fake;
	QList<QJsonObject> historyRequests;
	const QJsonObject h1 = sessionInfoJson(u"ses_h1"_s, {.title = u"H1"_s, .createdAt = 10, .live = false, .closedAt = 100});
	const QJsonObject h2 = sessionInfoJson(u"ses_h2"_s, {.title = u"H2"_s, .createdAt = 20, .live = false, .closedAt = 200});
	const QJsonObject live1 = sessionInfoJson(u"ses_l1"_s, {.title = u"L1"_s, .createdAt = 30, .live = true});
	fake.onRequest = [&](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray{live1}}});
		}
		else if(op == u"list_history"_s)
		{
			historyRequests.append(request);
			fake.respond(request, {{u"sessions"_s, QJsonArray{h2, h1}}, {u"total"_s, 2}});
		}
	};

	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();

	QTRY_COMPARE(directory.live().count(), 1);
	QTRY_COMPARE(directory.history().count(), 2);
	const qsizetype requestsAfterInit = historyRequests.size();

	// 1. Resuming ses_h2 sends only SessionsFrame (no HistoryChanged) -> removes ses_h2 from history with 0 RPCs.
	const QJsonObject h2Live = sessionInfoJson(u"ses_h2"_s, {.title = u"H2"_s, .createdAt = 20, .live = true});
	fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{live1, h2Live}}});
	QTRY_COMPARE(directory.live().count(), 2);
	QCOMPARE(ids(directory.history()), (QStringList{u"ses_h1"_s}));
	QTest::qWait(200);
	QCOMPARE(historyRequests.size(), requestsAfterInit);

	// 1b. Same live ID set with only attached count/title changes -> only setLive, 0 list_history RPCs even past HistoryDelay.
	const QJsonObject h2Attached = sessionInfoJson(u"ses_h2"_s, {.title = u"H2 active"_s, .createdAt = 20, .attached = 1, .live = true});
	fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{live1, h2Attached}}});
	QTRY_VERIFY(directory.find(u"ses_h2"_s) != nullptr && directory.find(u"ses_h2"_s)->attached == 1);
	QCOMPARE(directory.find(u"ses_h2"_s)->title, u"H2 active"_s);
	QTest::qWait(1150);
	QCOMPARE(historyRequests.size(), requestsAfterInit);

	// 2. Closing ses_h2: SessionsFrame followed by HistoryChanged(Upserted) -> 0 list_history RPCs.
	const QJsonObject h2Closed = sessionInfoJson(u"ses_h2"_s, {.title = u"H2"_s, .createdAt = 20, .live = false, .closedAt = 400});
	fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{live1}}});
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"upserted"_s}, {u"session"_s, h2Closed}}},
	           {u"total"_s, 2}});
	QTRY_COMPARE(directory.history().count(), 2);
	QCOMPARE(ids(directory.history()), (QStringList{u"ses_h2"_s, u"ses_h1"_s}));
	QTest::qWait(200);
	QCOMPARE(historyRequests.size(), requestsAfterInit);

	// 3. Reversed arrival order: HistoryChanged(Upserted) arrives 1ms before SessionsFrame on close -> 0 RPCs and session stays in history!
	const QJsonObject l1Closed = sessionInfoJson(u"ses_l1"_s, {.title = u"L1"_s, .createdAt = 30, .live = false, .closedAt = 500});
	fake.send({{u"kind"_s, u"history_changed"_s},
	           {u"change"_s, QJsonObject{{u"kind"_s, u"upserted"_s}, {u"session"_s, l1Closed}}},
	           {u"total"_s, 3}});
	QTRY_COMPARE(directory.history().count(), 3);
	fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray()}});
	QTRY_COMPARE(directory.live().count(), 0);
	QTest::qWait(200);
	QCOMPARE(ids(directory.history()), (QStringList{u"ses_l1"_s, u"ses_h2"_s, u"ses_h1"_s}));
	QCOMPARE(historyRequests.size(), requestsAfterInit);

	// 4. Reload and legacy (nullopt change) HistoryChanged frames still trigger full refresh fallback.
	fake.send({{u"kind"_s, u"history_changed"_s}, {u"change"_s, QJsonObject{{u"kind"_s, u"reload"_s}}}});
	QTRY_VERIFY(historyRequests.size() >= requestsAfterInit + 2);
	const qsizetype requestsAfterReload = historyRequests.size();
	fake.send({{u"kind"_s, u"history_changed"_s}});
	QTRY_VERIFY(historyRequests.size() >= requestsAfterReload + 2);
}

void TstSessionList::infoEventUpdatesAttachedOnlyChangesOnKnownLiveSessions()
{
	FakeBackend fake;
	const QJsonObject live1 = sessionInfoJson(u"ses_1"_s, {.title = u"Live 1"_s, .createdAt = 10, .attached = 0, .live = true});
	fake.onRequest = [&fake, &live1](const QJsonObject& request) {
		const QString op = request.value(u"op"_s).toString();
		if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray{live1}}});
		}
		else if(op == u"list_history"_s)
		{
			fake.respond(request, {{u"sessions"_s, QJsonArray()}, {u"total"_s, 0}});
		}
	};
	workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
	Backend& backend = connection.backend();
	SessionDirectory directory(connection);
	backend.start();
	QTRY_COMPARE(directory.live().count(), 1);
	QCOMPARE(directory.find(u"ses_1"_s)->attached, 0u);

	QSignalSpy liveChanged(&directory, &SessionDirectory::liveChanged);
	QJsonObject attachedInfo = live1;
	attachedInfo[u"attached"_s] = 1;
	fake.send({{u"kind"_s, u"event"_s},
	           {u"session_id"_s, u"ses_1"_s},
	           {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, attachedInfo}}}});
	QTRY_COMPARE(directory.find(u"ses_1"_s)->attached, 1u);
	QCOMPARE(directory.live().data(directory.live().index(0), SessionListModel::AttachedRole).toInt(), 1);
	QVERIFY(liveChanged.count() >= 1);

	liveChanged.clear();
	QJsonObject detachedInfo = live1;
	detachedInfo[u"attached"_s] = 0;
	fake.send({{u"kind"_s, u"event"_s},
	           {u"session_id"_s, u"ses_1"_s},
	           {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, detachedInfo}}}});
	QTRY_COMPARE(directory.find(u"ses_1"_s)->attached, 0u);
	QCOMPARE(directory.live().data(directory.live().index(0), SessionListModel::AttachedRole).toInt(), 0);
	QVERIFY(liveChanged.count() >= 1);

	// Info events for unknown/closed sessions must not synthesize ghost live entries.
	liveChanged.clear();
	const QJsonObject ghostInfo = sessionInfoJson(u"ses_ghost"_s, {.title = u"Ghost"_s, .createdAt = 20, .attached = 0, .live = true});
	fake.send({{u"kind"_s, u"event"_s},
	           {u"session_id"_s, u"ses_ghost"_s},
	           {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, ghostInfo}}}});
	QTest::qWait(100);
	QCOMPARE(directory.live().count(), 1);
	QVERIFY(directory.find(u"ses_ghost"_s) == nullptr);
	QCOMPARE(liveChanged.count(), 0);
}
QTEST_MAIN(TstSessionList)
#include "tst_session_list.moc"
