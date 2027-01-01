#include "client/backend.h"
#include "coro_test.h"
#include "fake_backend.h"
#include "session/session_controller.h"
#include "session_test_data.h"

#include <QJsonArray>
#include <QPointer>
#include <QScopeGuard>
#include <QSignalSpy>
#include <QTimer>
#include <QtTest>

#include <algorithm>
#include <functional>
#include <memory>

using namespace Qt::StringLiterals;
using namespace refgui;
using namespace refgui::test;
using refgui::client::Backend;
using refgui::session::ConversationModel;
using refgui::session::SessionController;

namespace
{

constexpr int ReconnectTimeoutMs = 8000; // the backend retries after a second
constexpr int SettleMs = 50;              // time for a frame in flight to be handled

QJsonObject infoJson(const QString& id, const QString& state)
{
	return sessionInfoJson(id, {.name = u"one"_s, .title = u"A title"_s, .state = state, .attached = 1});
}

QJsonObject messageJson(const QString& id, const QString& role, const QString& text, bool ended)
{
	return {{u"id"_s, id},
	        {u"role"_s, role},
	        {u"time"_s, 1},
	        {u"time_end"_s, ended ? QJsonValue(2) : QJsonValue()},
	        {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
	        {u"parts"_s, text.isEmpty() ? QJsonArray() : QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, text}, {u"time"_s, 1}}}}};
}

QJsonObject snapshotJson(const QString& id, const QString& state, const QJsonArray& messages)
{
	return {{u"snapshot"_s, QJsonObject{{u"info"_s, infoJson(id, state)}, {u"messages"_s, messages}, {u"more_before"_s, false}}}};
}

QJsonObject eventFrame(const QString& sessionId, const QJsonObject& event)
{
	return {{u"kind"_s, u"event"_s}, {u"session_id"_s, sessionId}, {u"event"_s, event}};
}

QJsonObject questionJson(const QString& callId, const QString& text)
{
	const QJsonObject option{{u"label"_s, u"Yes"_s}, {u"description"_s, u"Do it"_s}, {u"default"_s, true}};
	const QJsonObject question{{u"question"_s, text}, {u"header"_s, u"Ask"_s}, {u"options"_s, QJsonArray{option}}, {u"multiple"_s, false}, {u"custom"_s, true}};
	return {{u"session_id"_s, u"ses_1"_s}, {u"message_id"_s, u"a1"_s}, {u"call_id"_s, callId}, {u"questions"_s, QJsonArray{question}}, {u"time"_s, 1}};
}

QJsonObject questionFrame(const QString& callId, const QString& text)
{
	return eventFrame(u"ses_1"_s, {{u"type"_s, u"question"_s}, {u"request"_s, questionJson(callId, text)}});
}

QJsonObject deltaFrame(const QString& sessionId, const QString& messageId, qsizetype index, const QString& text)
{
	return eventFrame(sessionId,
	                  {{u"type"_s, u"delta"_s},
	                   {u"message_id"_s, messageId},
	                   {u"index"_s, static_cast<int>(index)},
	                   {u"delta"_s, QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, text}}}});
}

QJsonObject infoFrame(const QString& sessionId, const QString& state)
{
	return eventFrame(sessionId, {{u"type"_s, u"info"_s}, {u"info"_s, infoJson(sessionId, state)}});
}

QJsonObject messageFrame(const QString& sessionId, const QJsonObject& message)
{
	return eventFrame(sessionId, {{u"type"_s, u"message"_s}, {u"message"_s, message}});
}

// A backend that knows one session, "ses_1", with a user message and a reply.
struct Fixture
{
	explicit Fixture(bool observer = false)
		: backend(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s)
		, controller(backend)
	{
		snapshot = snapshotJson(u"ses_1"_s,
		                        u"idle"_s,
		                        {messageJson(u"u1"_s, u"user"_s, u"Hello"_s, true), messageJson(u"a1"_s, u"assistant"_s, u"Hi there"_s, true)});
		if(observer)
		{
			fake.onHello = [this](const QJsonObject& hello) { fake.respondHello(hello, proto::ProtocolVersion, true); };
		}
		fake.onRequest = [this](const QJsonObject& request) { answer(request); };
		backend.start();
		QTRY_COMPARE(backend.state(), Backend::State::Connected);
	}

	~Fixture()
	{
		backend.shutdown();
	}

	void answer(const QJsonObject& request)
	{
		const QString op = request.value(u"op"_s).toString();
		if(op == u"create_session")
		{
			fake.respond(request, {{u"session"_s, infoJson(u"ses_1"_s, u"idle"_s)}});
		}
		else if(op == u"attach")
		{
			if(!failAttach.isEmpty())
			{
				fake.fail(request, failAttach);
				return;
			}
			live = true;
			fake.respond(request, snapshot);
		}
		else if(op == u"messages")
		{
			fake.respond(request, {{u"messages"_s, olderPage}, {u"more_before"_s, olderHasMore}});
		}
		else if(op == u"detach")
		{
			fake.respond(request, {});
		}
		else if(op == u"prompt"_s || op == u"abort"_s || op == u"question_reply"_s || op == u"retry_now"_s || op == u"run_tool_now"_s
		        || op == u"permission_reply"_s)
		{
			if(!live) // like the backend: only a live session takes these
			{
				fake.fail(request, u"Session ses_1 is not live (attach to it first)."_s);
				return;
			}
			fake.respond(request, op == u"prompt" ? QJsonObject{{u"queued"_s, false}, {u"message_id"_s, u"u2"_s}} : QJsonObject{});
		}
	}

	// Answers Hello with an offer to restore ses_1, as the backend does after it stopped with the
	// session open; from then on the session is not live until it is attached again.
	void offerOnHello()
	{
		live = false;
		fake.onHello = [this](const QJsonObject& hello) {
			const QJsonObject candidate{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)}, {u"interrupted"_s, true}};
			QJsonObject result{{u"server_version"_s, FakeServerVersion}, {u"protocol"_s, proto::ProtocolVersion}};
			result.insert(u"restore_offer"_s, QJsonObject{{u"sessions"_s, QJsonArray{candidate}}});
			fake.respond(hello, result);
		};
	}

	QStringList ops() const
	{
		QStringList result;
		for(const QJsonObject& request : fake.requests())
		{
			result.append(request.value(u"op"_s).toString());
		}
		return result;
	}

	FakeBackend fake;
	Backend backend;
	SessionController controller;
	QJsonObject snapshot;
	QJsonArray olderPage;
	bool olderHasMore = false;
	bool live = true; // whether the backend has ses_1 live; only attach makes it so
	QString failAttach;  // while set, attach fails with this text
};

} // namespace

class TestSessionController : public QObject
{
	Q_OBJECT

private slots:
	void createShowsTheSnapshot();
	void attachFailureIsReported();
	void streamsAReplyAndTracksBusy();
	void ignoresEventsOfOtherSessions();
	void sendDoesNotEchoThePrompt();
	void abortAsksTheBackend();
	void attachesAgainAfterReconnect();
	void waitsWithTheReattachWhileTheSessionIsOffered();
	void aRequestInTheDeferredViewAttachesFirst();
	void aDeferredViewForgetsTheInterruptedRunAndItsRequestsAreRefused();
	void aFailedDeferredReattachStaysDeferred();
	void aFailedAttachOfADeferredSessionKeepsItDeferred();
	void aHelloWithoutTheOfferKeepsTheReattachWaiting();
	void passesOnErrors();
	void watcherAttachDoesNotTakeTheForeground();
	void awaitDropsLateCompletion_data();
	void awaitDropsLateCompletion();
	void upgradingAWatcherKeepsTheConversation_data();
	void upgradingAWatcherKeepsTheConversation();
	void detachedControllerIgnoresEventsAndAttachesAgain();
	void tracksTheQueuedPrompts();
	void pendingQuestionsComeWithTheSnapshot();
	void questionEventsAddAndResolvedOnesRemove();
	void questionReplyAsksTheBackend();
	void droppedQuestionIsForgotten();
	void loadsOlderMessagesInFront();
	void doesNotAskWhenNothingIsOlder();
	void showsSessionErrorsAtTheEndUntilTheNextPrompt();
	void attachAnsweredAfterTheControllerIsGone();
	void loadOlderAnsweredAfterTheControllerIsGone();
	void tracksActivelyWorkingAcrossStates();
	void attachSendsLimitAndPaginatesWithHysteresis();
	void jumpToMessageInAndOutOfWindowAndJumpToLatest();
	void retryNowRequestsBackend();
	void runDelayedToolRequestsBackend();
	void unlimitedWindowUses100PerPageAndNeverEvicts();
	void liveMessagesWhileBrowsingHistoryIncrementTotalOnly();
	void offWindowRepeatedMessageAndRemovedAndLoadNewerEnd();
	void preservesLastCompactionSeqAcrossJumpAndOffWindowCompaction();
	void locateAndJumpResolvesInWindowAndOlderMeta();
	void readOnlyForcesBackgroundAttachAndRejectsWrites();
	void observerSnapshotThenBarrierAndReset_data();
	void observerSnapshotThenBarrierAndReset();
	void streamingPendingChangesDoNotEmitSpuriousTurnSignals();
	void staleAttachDoesNotAdoptOrOverwriteState();
	void backgroundInvalidatesInFlightForegroundAttach();
};

void TestSessionController::createShowsTheSnapshot()
{
	Fixture f;

	const auto result = await(f.controller.create(u"/work"_s, u"build"_s, std::nullopt));

	QVERIFY(result && result->has_value());
	QCOMPARE(f.ops(), (QStringList{u"hello"_s, u"create_session"_s, u"attach"_s}));
	QCOMPARE(f.controller.sessionId(), u"ses_1"_s);
	QCOMPARE(f.controller.info().title, u"A title"_s);
	QCOMPARE(render(f.controller.model()), (QStringList{u"user:Hello"_s, u"markdown:Hi there"_s}));
	QVERIFY(!f.controller.isBusy());
}

void TestSessionController::attachFailureIsReported()
{
	Fixture f;
	f.fake.onRequest = [&f](const QJsonObject& request) { f.fake.fail(request, u"no such session"_s); };

	const auto result = await(f.controller.attach(u"ses_x"_s));

	QVERIFY(result);
	QVERIFY(!result->has_value());
	QCOMPARE(result->error().message, u"no such session"_s);
	QVERIFY(!f.controller.hasSession());
}

void TestSessionController::streamsAReplyAndTracksBusy()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QSignalSpy busy(&f.controller, &SessionController::busyChanged);

	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"u2"_s, u"user"_s, u"Again"_s, true)));
	f.fake.send(infoFrame(u"ses_1"_s, u"busy"_s));
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"a2"_s, u"assistant"_s, QString(), false)));
	QTRY_VERIFY(f.controller.isBusy());
	f.fake.send(deltaFrame(u"ses_1"_s, u"a2"_s, 0, u"Working on "_s));
	f.fake.send(deltaFrame(u"ses_1"_s, u"a2"_s, 0, u"it."_s));
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"a2"_s, u"assistant"_s, u"Working on it."_s, true)));
	f.fake.send(infoFrame(u"ses_1"_s, u"idle"_s));

	QTRY_VERIFY(!f.controller.isBusy());
	QVERIFY(f.controller.isTurnInProgress() || render(f.controller.model()).size() == 4);
	QTRY_VERIFY(!f.controller.isTurnInProgress());
	QCOMPARE(render(f.controller.model()),
	         (QStringList{u"user:Hello"_s, u"markdown:Hi there"_s, u"user:Again"_s, u"markdown:Working on it."_s}));
	QCOMPARE(busy.count(), 2);
}

void TestSessionController::ignoresEventsOfOtherSessions()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	f.fake.send(messageFrame(u"ses_other"_s, messageJson(u"u9"_s, u"user"_s, u"not for us"_s, true)));
	f.fake.send(infoFrame(u"ses_1"_s, u"busy"_s)); // a marker: handled after the frame above
	QTRY_VERIFY(f.controller.isBusy());

	QCOMPARE(contentRowCount(f.controller.model()), 2);
}

void TestSessionController::sendDoesNotEchoThePrompt()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	const auto result = await(f.controller.send(u"Do it"_s));

	QVERIFY(result && result->has_value());
	QCOMPARE(f.fake.requests().last().value(u"op"_s).toString(), u"prompt"_s);
	QCOMPARE(f.fake.requests().last().value(u"session_id"_s).toString(), u"ses_1"_s);
	QCOMPARE(f.fake.requests().last().value(u"text"_s).toString(), u"Do it"_s);
	QCOMPARE(contentRowCount(f.controller.model()), 2);
}

void TestSessionController::abortAsksTheBackend()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	const auto result = await(f.controller.abort());

	QVERIFY(result && result->has_value());
	QCOMPARE(f.fake.requests().last().value(u"op"_s).toString(), u"abort"_s);
	QCOMPARE(f.fake.requests().last().value(u"session_id"_s).toString(), u"ses_1"_s);
}

void TestSessionController::attachesAgainAfterReconnect()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	f.snapshot = snapshotJson(u"ses_1"_s, u"idle"_s, {messageJson(u"u1"_s, u"user"_s, u"Hello"_s, true), messageJson(u"a1"_s, u"assistant"_s, u"Hi there, and more"_s, true)});

	f.fake.socket()->close();

	QTRY_COMPARE_WITH_TIMEOUT(f.ops(), (QStringList{u"hello"_s, u"attach"_s, u"hello"_s, u"attach"_s}), ReconnectTimeoutMs);
	QTRY_COMPARE(render(f.controller.model()).last(), u"markdown:Hi there, and more"_s);
	QCOMPARE(f.fake.requests().last().value(u"session_id"_s).toString(), u"ses_1"_s);
}

// The backend stopped while the session was open and offers to restore it: attaching would load
// it without that, so the reattach waits for resumeDeferredReattach().
void TestSessionController::waitsWithTheReattachWhileTheSessionIsOffered()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	f.offerOnHello();

	f.fake.socket()->close();

	QTRY_VERIFY_WITH_TIMEOUT(f.backend.isRestoreOffered(u"ses_1"_s), ReconnectTimeoutMs); // Hello of the new connection
	QTest::qWait(SettleMs);
	QCOMPARE(f.ops(), (QStringList{u"hello"_s, u"attach"_s, u"hello"_s}));
	QVERIFY(f.controller.isAttached());
	QVERIFY(f.controller.isReattachDeferred());

	f.controller.resumeDeferredReattach();

	QTRY_COMPARE(f.ops(), (QStringList{u"hello"_s, u"attach"_s, u"hello"_s, u"attach"_s}));
}

// A prompt in the deferred view attaches first, as in the TUI: the backend does not have the
// session live, and attaching it drops the offer.
void TestSessionController::aRequestInTheDeferredViewAttachesFirst()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	f.offerOnHello();

	f.fake.socket()->close();

	QTRY_VERIFY_WITH_TIMEOUT(f.backend.isRestoreOffered(u"ses_1"_s), ReconnectTimeoutMs);
	QTest::qWait(SettleMs);
	QVERIFY(f.controller.isReattachDeferred());

	QVERIFY(await(f.controller.send(u"Hi again"_s)));

	QTRY_COMPARE(f.ops(), (QStringList{u"hello"_s, u"attach"_s, u"hello"_s, u"attach"_s, u"prompt"_s}));
	QVERIFY(!f.controller.isReattachDeferred());
}

// The run the backend stopped does not go on: the deferred view shows the session idle, without
// the queued prompt and the question, and Stop, Retry, Run now and the answers go to the backend
// as they are, which refuses them. Attaching first would drop the offer.
void TestSessionController::aDeferredViewForgetsTheInterruptedRunAndItsRequestsAreRefused()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QJsonObject running = infoJson(u"ses_1"_s, u"waiting_question"_s);
	running.insert(u"busy_since"_s, 5);
	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"info"_s}, {u"info"_s, running}}));
	f.fake.send(questionFrame(u"c1"_s, u"Continue?"_s));
	const QJsonObject queued = messageJson(u"u2"_s, u"user"_s, u"Later"_s, false);
	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"queue"_s}, {u"messages"_s, QJsonArray{queued}}}));
	QTRY_COMPARE(f.controller.pendingQuestions().size(), 1);
	QTRY_COMPARE(f.controller.queued().size(), 1);
	QVERIFY(f.controller.isBusy());
	QCOMPARE(f.controller.info().busySince.value_or(0), 5);
	f.offerOnHello();

	f.fake.socket()->close();

	QTRY_VERIFY_WITH_TIMEOUT(f.backend.isRestoreOffered(u"ses_1"_s), ReconnectTimeoutMs);
	QTest::qWait(SettleMs);
	QVERIFY(f.controller.isReattachDeferred());
	QCOMPARE(f.controller.info().status.state, proto::SessionStatus::State::Idle);
	QVERIFY(!f.controller.info().busySince.has_value());
	QVERIFY(!f.controller.isTurnInProgress());
	QVERIFY(f.controller.pendingQuestions().isEmpty());
	QVERIFY(f.controller.queued().isEmpty());

	const QString notLive = u"Session ses_1 is not live (attach to it first)."_s;
	const auto stopped = await(f.controller.abort());
	QVERIFY(stopped && !stopped->has_value());
	QCOMPARE(stopped->error().message, notLive);
	const auto retried = await(f.controller.retryNow());
	QVERIFY(retried && !retried->has_value());
	QCOMPARE(retried->error().message, notLive);
	const auto run = await(f.controller.runDelayedTool(u"c1"_s));
	QVERIFY(run && !run->has_value());
	QCOMPARE(run->error().message, notLive);
	const auto allowed = await(f.controller.permissionReply(u"c1"_s, true, false));
	QVERIFY(allowed && !allowed->has_value());
	QCOMPARE(allowed->error().message, notLive);
	const auto answered = await(f.controller.questionReply(u"c1"_s, std::nullopt));
	QVERIFY(answered && !answered->has_value());
	QCOMPARE(answered->error().message, notLive);

	QCOMPARE(f.ops(),
	         (QStringList{u"hello"_s, u"attach"_s, u"hello"_s, u"abort"_s, u"retry_now"_s, u"run_tool_now"_s, u"permission_reply"_s,
	                   u"question_reply"_s}));
	QVERIFY(f.controller.isReattachDeferred());
	QVERIFY(f.backend.isRestoreOffered(u"ses_1"_s)); // nothing attached the session, so the offer stands
}

// Attaching again fails (the session is gone, the connection dropped): the reattach keeps waiting
// for the offer; the view is neither attached nor let go by mistake.
void TestSessionController::aFailedDeferredReattachStaysDeferred()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	f.offerOnHello();
	f.failAttach = u"no such session"_s;

	f.fake.socket()->close();

	QTRY_VERIFY_WITH_TIMEOUT(f.backend.isRestoreOffered(u"ses_1"_s), ReconnectTimeoutMs);
	QTest::qWait(SettleMs);
	QVERIFY(f.controller.isReattachDeferred());
	QSignalSpy failures(&f.controller, &SessionController::reattachFailed);

	const auto failed = await(f.controller.resumeDeferredReattach());

	QVERIFY(failed && !failed->has_value());
	QCOMPARE(failed->error().message, u"no such session"_s);
	QCOMPARE(failures.count(), 1);
	QVERIFY(f.controller.isReattachDeferred());

	f.failAttach.clear();
	QVERIFY(await(f.controller.resumeDeferredReattach()));

	QVERIFY(!f.controller.isReattachDeferred());
	QCOMPARE(f.ops(), (QStringList{u"hello"_s, u"attach"_s, u"hello"_s, u"attach"_s, u"attach"_s}));
}

// The same for attach(), which takes the waiting reattach as done once it is out.
void TestSessionController::aFailedAttachOfADeferredSessionKeepsItDeferred()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	f.offerOnHello();

	f.fake.socket()->close();

	QTRY_VERIFY_WITH_TIMEOUT(f.backend.isRestoreOffered(u"ses_1"_s), ReconnectTimeoutMs);
	QTest::qWait(SettleMs);
	QVERIFY(f.controller.isReattachDeferred());
	f.failAttach = u"no such session"_s;

	const auto failed = await(f.controller.attach(u"ses_1"_s));

	QVERIFY(failed && !failed->has_value());
	QVERIFY(f.controller.isReattachDeferred());
	QVERIFY(!f.controller.isAttaching());

	f.failAttach.clear();
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	QVERIFY(!f.controller.isReattachDeferred());
	QCOMPARE(f.controller.info().status.state, proto::SessionStatus::State::Idle);
}

// Another front end answered the offer while we were disconnected: the next Hello has none, which
// does not say whether the session came back. The reattach keeps waiting for Workspace, which
// resumes it once the live list has the session.
void TestSessionController::aHelloWithoutTheOfferKeepsTheReattachWaiting()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	f.offerOnHello();

	f.fake.socket()->close();

	QTRY_VERIFY_WITH_TIMEOUT(f.backend.isRestoreOffered(u"ses_1"_s), ReconnectTimeoutMs);
	QTest::qWait(SettleMs);
	QVERIFY(f.controller.isReattachDeferred());
	f.fake.onHello = {}; // the default Hello: no offer
	f.live = true;       // the other front end brought the session back

	f.fake.socket()->close();

	QTRY_COMPARE_WITH_TIMEOUT(f.ops(), (QStringList{u"hello"_s, u"attach"_s, u"hello"_s, u"hello"_s}), ReconnectTimeoutMs);
	QTest::qWait(SettleMs);
	QVERIFY(!f.backend.isRestoreOffered(u"ses_1"_s));
	QVERIFY(f.controller.isReattachDeferred());
	QVERIFY(f.controller.isAttached());

	QVERIFY(await(f.controller.resumeDeferredReattach()));

	QCOMPARE(f.ops(), (QStringList{u"hello"_s, u"attach"_s, u"hello"_s, u"hello"_s, u"attach"_s}));
	QVERIFY(!f.controller.isReattachDeferred());
}

void TestSessionController::passesOnErrors()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QSignalSpy errors(&f.controller, &SessionController::errorReported);

	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"error"_s}, {u"text"_s, u"it broke"_s}}));

	QTRY_COMPARE(errors.count(), 1);
	QCOMPARE(errors.first().first().toString(), u"it broke"_s);
}

void TestSessionController::watcherAttachDoesNotTakeTheForeground()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s, false)));

	QCOMPARE(f.fake.requests().last().value(u"op"_s).toString(), u"attach"_s);
	QCOMPARE(f.fake.requests().last().value(u"foreground"_s).toBool(), false);
	QVERIFY(f.controller.isAttached());
}

void TestSessionController::awaitDropsLateCompletion_data()
{
	QTest::addColumn<bool>("closeOnExit");
	QTest::newRow("late-success-during-next-wait") << false;
	QTest::newRow("shutdown-after-timeout") << true;
}

void TestSessionController::awaitDropsLateCompletion()
{
	QFETCH(bool, closeOnExit);
	auto immediate = await([]() -> QCoro::Task<std::unique_ptr<int>> { co_return std::make_unique<int>(42); }());
	QVERIFY(immediate);
	const auto moved = std::move(*immediate);
	QVERIFY(moved && *moved == 42);

	using WatchResult = client::Result<QList<proto::SessionInfo>>;
	struct Probe
	{
		int completions = 0;
		std::optional<WatchResult> reply;
	};
	const auto observe = [](QCoro::Task<WatchResult> pending, std::shared_ptr<Probe> record,
	                        std::function<void()> onSuccess) -> QCoro::Task<WatchResult> {
		auto result = co_await pending;
		++record->completions;
		record->reply = result;
		if(result && onSuccess)
		{
			onSuccess();
		}
		co_return result;
	};
	const auto probe = std::make_shared<Probe>();
	std::optional<WatchResult> timedOut;
	{
		Fixture f;
		const QPointer<FakeBackend> fake(&f.fake);
		std::function<void()> onSuccess;
		if(!closeOnExit)
		{
			// Only reject the second request on a later turn, after the old continuation ran.
			onSuccess = [fake] {
				if(!fake || fake->requests().isEmpty())
				{
					return;
				}
				const auto next = fake->requests().last();
				QTimer::singleShot(0, fake.data(), [fake, next] {
					if(fake)
					{
						fake->fail(next, u"second request refused"_s, u"probe_rejected"_s);
					}
				});
			};
		}

		const auto count = f.fake.requests().size();
		auto task = observe(f.backend.client().watchAll(true), probe, std::move(onSuccess));
		auto cancel = qScopeGuard([&f] { f.backend.shutdown(); });
		QTRY_COMPARE(f.fake.requests().size(), count + 1);
		const auto old = f.fake.requests().last();
		QCOMPARE(old.value(u"op"_s).toString(), u"watch_all"_s);
		QVERIFY(old.value(u"enabled"_s).toBool());
		QVERIFY(old.value(u"id"_s).toInteger() > 0);

		// The fake holds this request indefinitely; the timer is not racing a reply.
		timedOut = refgui::test::detail::awaitResult(std::move(task), std::chrono::milliseconds::zero());
		cancel.dismiss();
		QVERIFY(!timedOut);
		QCOMPARE(probe->completions, 0);
		if(!closeOnExit)
		{
			f.fake.onRequest = [fake, old](const QJsonObject& request) {
				if(fake && request.value(u"op"_s).toString() == u"watch_all" && !request.value(u"enabled"_s).toBool(true))
				{
					fake->respond(old, {{u"sessions"_s, QJsonArray()}});
				}
			};
			const auto second = await(f.backend.client().watchAll(false));
			f.fake.onRequest = {};
			QCOMPARE(f.fake.requests().size(), count + 2);
			const auto nextId = f.fake.requests().last().value(u"id"_s).toInteger();
			QVERIFY(nextId > 0 && nextId != old.value(u"id"_s).toInteger());
			QVERIFY(second && !second->has_value());
			QCOMPARE(second->error().message, u"second request refused"_s);
			QCOMPARE(second->error().code, u"probe_rejected"_s);
			QVERIFY(second->error().serverRejected);
		}
	} // With no reply, the fixture destructor closes the client and resumes the old task.
	QVERIFY(!timedOut);
	QCOMPARE(probe->completions, 1);
	QVERIFY(probe->reply);
	if(closeOnExit)
	{
		QVERIFY(!probe->reply->has_value());
		QCOMPARE(probe->reply->error().message, client::ConnectionClosed);
		QVERIFY(!probe->reply->error().serverRejected);
	}
	else
	{
		QVERIFY(probe->reply->has_value() && probe->reply->value().isEmpty());
	}
}

void TestSessionController::upgradingAWatcherKeepsTheConversation_data()
{
	QTest::addColumn<bool>("viaBackground");
	QTest::newRow("repeat-attach") << false;
	QTest::newRow("watch-all-background") << true;
}

void TestSessionController::upgradingAWatcherKeepsTheConversation()
{
	QFETCH(bool, viaBackground);
	Fixture f;
	const QString sid = u"ses_1"_s;
	qsizetype count = f.fake.requests().size();
	if(viaBackground)
	{
		// Controller only: WatchAll is already enabled before the tile is promoted.
		f.fake.onRequest = [&f](const QJsonObject& request) {
			if(request.value(u"op"_s).toString() == u"watch_all")
			{
				f.fake.respond(request, {{u"sessions"_s, QJsonArray()}});
				return;
			}
			f.answer(request);
		};
		const auto watching = await(f.backend.client().watchAll(true));
		QVERIFY(watching && watching->has_value());
		++count;
		QCOMPARE(f.fake.requests().size(), count);
		const auto request = f.fake.requests().last();
		QVERIFY(request.value(u"op"_s).toString() == u"watch_all" && request.value(u"enabled"_s).toBool());
	}
	const auto attachedAs = [&](bool foreground) {
		const auto request = f.fake.requests().last();
		return request.value(u"op"_s).toString() == u"attach" && request.value(u"session_id"_s).toString() == sid
		       && request.value(u"foreground"_s).isBool() && request.value(u"foreground"_s).toBool() == foreground
		       && f.controller.sessionId() == sid && f.controller.isAttached() && f.controller.isForeground() == foreground;
	};

	f.snapshot = snapshotJson(sid, u"idle"_s, {messageJson(u"u1"_s, u"user"_s, u"Hello"_s, true)});
	const auto watcher = await(f.controller.attach(sid, false));
	QVERIFY(watcher && watcher->has_value());
	++count;
	QCOMPARE(f.fake.requests().size(), count);
	QVERIFY(attachedAs(false));
	QSignalSpy resets(&f.controller.model(), &QAbstractItemModel::modelReset);

	f.snapshot = snapshotJson(sid, u"idle"_s, {messageJson(u"u1"_s, u"user"_s, u"Changed"_s, true)});
	const auto foreground = await(f.controller.attach(sid, true));
	QVERIFY(foreground && foreground->has_value());
	++count;
	QCOMPARE(f.fake.requests().size(), count);
	QVERIFY(attachedAs(true));
	QCOMPARE(resets.count(), 0);
	QVERIFY(render(f.controller.model()) == QStringList{u"user:Hello"_s});

	// Repeating Attach changes the controller's mode; only background() sends Detach.
	const auto background = await(viaBackground ? f.controller.background() : f.controller.attach(sid, false));
	QVERIFY(background && background->has_value());
	++count;
	QCOMPARE(f.fake.requests().size(), count);
	QVERIFY(f.controller.isAttached() && !f.controller.isForeground());
	QVERIFY(render(f.controller.model()) == QStringList{u"user:Hello"_s});
	if(viaBackground)
	{
		const auto request = f.fake.requests().last();
		QVERIFY(request.value(u"op"_s).toString() == u"detach" && request.value(u"session_id"_s).toString() == sid);
		QVERIFY(!f.controller.isBusy());
		f.fake.send(infoFrame(sid, u"busy"_s));
		QTRY_VERIFY(f.controller.isBusy());
		f.fake.send(infoFrame(sid, u"idle"_s));
		QTRY_VERIFY(!f.controller.isBusy());
	}
	else
	{
		QVERIFY(attachedAs(false));
	}

	// Already subscribed: even a Reset *before* the promotion reply wins over its snapshot.
	f.fake.onRequest = [&f, sid](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() != u"attach" || !request.value(u"foreground"_s).toBool())
		{
			f.answer(request);
			return;
		}
		f.fake.send(eventFrame(sid, {{u"type"_s, u"reset"_s}, {u"messages"_s, QJsonArray()}}));
		f.answer(request);
		f.fake.send(infoFrame(sid, u"busy"_s));
	};
	const auto promoted = await(f.controller.attach(sid, true));
	QVERIFY(promoted && promoted->has_value());
	QTRY_VERIFY(f.controller.isBusy());
	QCOMPARE(f.fake.requests().size(), count + 1);
	QVERIFY(attachedAs(true));
	QVERIFY(!f.controller.model().containsMessage(u"u1"_s));
	QCOMPARE(f.controller.totalMessages(), 0);
}

void TestSessionController::detachedControllerIgnoresEventsAndAttachesAgain()
{
	Fixture f;
	f.snapshot = snapshotJson(u"ses_1"_s, u"idle"_s, {messageJson(u"u1"_s, u"user"_s, u"Hello"_s, true)});
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	QVERIFY(await(f.controller.detach()));
	QVERIFY(!f.controller.isAttached());
	QCOMPARE(f.controller.sessionId(), u"ses_1"_s);
	QCOMPARE(f.fake.requests().last().value(u"op"_s).toString(), u"detach"_s);

	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"message"_s}, {u"message"_s, messageJson(u"u2"_s, u"user"_s, u"Missed"_s, true)}}));
	QTest::qWait(SettleMs);
	QCOMPARE(render(f.controller.model()), (QStringList{u"user:Hello"_s}));

	f.snapshot = snapshotJson(u"ses_1"_s, u"idle"_s, {messageJson(u"u1"_s, u"user"_s, u"Hello"_s, true), messageJson(u"u2"_s, u"user"_s, u"Missed"_s, true)});
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QCOMPARE(render(f.controller.model()), (QStringList{u"user:Hello"_s, u"user:Missed"_s}));
}

void TestSessionController::tracksTheQueuedPrompts()
{
	Fixture f;
	f.snapshot[u"snapshot"_s] = [&]
	{
		QJsonObject snapshot = f.snapshot.value(u"snapshot"_s).toObject();
		snapshot[u"queued"_s] = QJsonArray{messageJson(u"q1"_s, u"user"_s, u"First"_s, false)};
		return snapshot;
	}();
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QCOMPARE(f.controller.queued().size(), 1);
	QCOMPARE(f.controller.queued().first().id, u"q1"_s);

	QSignalSpy changed(&f.controller, &SessionController::queueChanged);
	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"queue"_s}, {u"messages"_s, QJsonArray()}}));
	QTRY_COMPARE(changed.count(), 1);
	QVERIFY(f.controller.queued().isEmpty());
}

void TestSessionController::pendingQuestionsComeWithTheSnapshot()
{
	Fixture f;
	QJsonObject snapshot = f.snapshot.value(u"snapshot"_s).toObject();
	snapshot[u"pending_questions"_s] = QJsonArray{questionJson(u"c1"_s, u"First?"_s)};
	f.snapshot[u"snapshot"_s] = snapshot;

	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	QCOMPARE(f.controller.pendingQuestions().size(), 1);
	QCOMPARE(f.controller.pendingQuestions().first().callId, u"c1"_s);
	QCOMPARE(f.controller.pendingQuestions().first().questions.first().question, u"First?"_s);
}

void TestSessionController::questionEventsAddAndResolvedOnesRemove()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QSignalSpy changed(&f.controller, &SessionController::questionsChanged);

	f.fake.send(questionFrame(u"c1"_s, u"First?"_s));
	QTRY_COMPARE(changed.count(), 1);
	f.fake.send(questionFrame(u"c1"_s, u"First?"_s)); // a repeat changes nothing
	f.fake.send(questionFrame(u"c2"_s, u"Second?"_s));
	QTRY_COMPARE(changed.count(), 2);
	QCOMPARE(f.controller.pendingQuestions().size(), 2);
	QCOMPARE(f.controller.pendingQuestions().first().callId, u"c1"_s); // the oldest first

	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"question_resolved"_s}, {u"call_id"_s, u"c1"_s}}));
	QTRY_COMPARE(changed.count(), 3);
	QCOMPARE(f.controller.pendingQuestions().size(), 1);
	QCOMPARE(f.controller.pendingQuestions().first().callId, u"c2"_s);
}

void TestSessionController::questionReplyAsksTheBackend()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	const auto answered = await(f.controller.questionReply(u"c1"_s, QList<QStringList>{{u"Yes"_s}, {}}));

	QVERIFY(answered && answered->has_value());
	const QJsonObject request = f.fake.requests().last();
	QCOMPARE(request.value(u"op"_s).toString(), u"question_reply"_s);
	QCOMPARE(request.value(u"session_id"_s).toString(), u"ses_1"_s);
	QCOMPARE(request.value(u"call_id"_s).toString(), u"c1"_s);
	QCOMPARE(request.value(u"answers"_s).toArray(), (QJsonArray{QJsonArray{u"Yes"_s}, QJsonArray{}}));

	QVERIFY(await(f.controller.questionReply(u"c1"_s, std::nullopt)));
	QVERIFY(f.fake.requests().last().value(u"answers"_s).isNull()); // dismissed
}

void TestSessionController::droppedQuestionIsForgotten()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	f.fake.send(questionFrame(u"c1"_s, u"First?"_s));
	QTRY_COMPARE(f.controller.pendingQuestions().size(), 1);
	QSignalSpy changed(&f.controller, &SessionController::questionsChanged);

	f.controller.dropQuestion(u"other"_s);
	QVERIFY(changed.isEmpty());
	f.controller.dropQuestion(u"c1"_s);

	QCOMPARE(changed.count(), 1);
	QVERIFY(f.controller.pendingQuestions().isEmpty());
}

void TestSessionController::loadsOlderMessagesInFront()
{
	Fixture f;
	f.snapshot[u"snapshot"_s] = [&] {
		QJsonObject snapshot = f.snapshot.value(u"snapshot"_s).toObject();
		snapshot[u"more_before"_s] = true;
		return snapshot;
	}();
	f.olderPage = {messageJson(u"u0"_s, u"user"_s, u"Earlier"_s, true)};
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QVERIFY(f.controller.hasMoreBefore());
	QSignalSpy resets(&f.controller.model(), &QAbstractItemModel::modelReset);
	QSignalSpy aboutToPrepend(&f.controller, &SessionController::aboutToPrependPage);
	QSignalSpy prepended(&f.controller, &SessionController::prependedPage);

	QVERIFY(await(f.controller.loadOlder()));

	QCOMPARE(render(f.controller.model()).first(), u"user:Earlier"_s);
	QVERIFY(!f.controller.hasMoreBefore());
	QVERIFY(!f.controller.isLoadingOlder());
	QCOMPARE(resets.count(), 1);
	QCOMPARE(aboutToPrepend.count(), 1);
	QCOMPARE(prepended.count(), 1);
	const QJsonObject request = f.fake.requests().last();
	QCOMPARE(request.value(u"op"_s).toString(), u"messages"_s);
	QCOMPARE(request.value(u"before"_s).toString(), u"u1"_s);
}

void TestSessionController::doesNotAskWhenNothingIsOlder()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QVERIFY(!f.controller.hasMoreBefore());

	QVERIFY(await(f.controller.loadOlder()));

	QVERIFY(!f.ops().contains(u"messages"_s));
}

void TestSessionController::showsSessionErrorsAtTheEndUntilTheNextPrompt()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"error"_s}, {u"text"_s, u"Provider rejected the request"_s}}));
	QTRY_COMPARE(f.controller.model().tailError(), u"Provider rejected the request"_s);
	QCOMPARE(render(f.controller.model()).last(), u"error:Provider rejected the request"_s);

	QVERIFY(await(f.controller.send(u"again"_s)));
	QVERIFY(f.controller.model().tailError().isEmpty());
	QCOMPARE(render(f.controller.model()).size(), 2);
}

// An answer that arrives after the controller was destroyed must not touch it. The test passes without a
// sanitizer too, but then the waiting caller must at least be told that the request came to nothing.
void TestSessionController::attachAnsweredAfterTheControllerIsGone()
{
	Fixture f;
	std::optional<SessionController::Result<void>> outcome;
	QJsonObject held;
	f.fake.onRequest = [&](const QJsonObject& request) { held = request; };
	auto gone = std::make_unique<SessionController>(f.backend);
	[](SessionController& controller, std::optional<SessionController::Result<void>>& out) -> QCoro::Task<> {
		out = co_await controller.attach(u"ses_1"_s);
	}(*gone, outcome);
	QTRY_VERIFY(!held.isEmpty());

	gone.reset();
	f.fake.respond(held, f.snapshot);

	QTRY_VERIFY(outcome.has_value());
	QVERIFY(!*outcome);
}

void TestSessionController::loadOlderAnsweredAfterTheControllerIsGone()
{
	Fixture f;
	f.snapshot[u"snapshot"_s] = [&] {
		QJsonObject snapshot = f.snapshot.value(u"snapshot"_s).toObject();
		snapshot[u"more_before"_s] = true;
		return snapshot;
	}();
	auto gone = std::make_unique<SessionController>(f.backend);
	QVERIFY(await(gone->attach(u"ses_1"_s)));
	std::optional<SessionController::Result<void>> outcome;
	QJsonObject held;
	f.fake.onRequest = [&](const QJsonObject& request) { held = request; };
	[](SessionController& controller, std::optional<SessionController::Result<void>>& out) -> QCoro::Task<> {
		out = co_await controller.loadOlder();
	}(*gone, outcome);
	QTRY_VERIFY(!held.isEmpty());

	gone.reset();
	f.fake.respond(held, {{u"messages"_s, QJsonArray()}, {u"more_before"_s, false}});

	QTRY_VERIFY(outcome.has_value());
	QVERIFY(!*outcome);
}

void TestSessionController::tracksActivelyWorkingAcrossStates()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QVERIFY(!f.controller.isActivelyWorking());
	QVERIFY(!f.controller.isBusy());

	QSignalSpy working(&f.controller, &SessionController::activelyWorkingChanged);

	// Idle -> Busy: actively working.
	f.fake.send(infoFrame(u"ses_1"_s, u"busy"_s));
	QTRY_VERIFY(f.controller.isActivelyWorking());
	QCOMPARE(working.count(), 1);

	// Busy -> WaitingPermission: stops actively working while paused on user, though session stays busy.
	f.fake.send(infoFrame(u"ses_1"_s, u"waiting_permission"_s));
	QTRY_VERIFY(!f.controller.isActivelyWorking());
	QVERIFY(f.controller.isBusy());
	QVERIFY(f.controller.isTurnInProgress());
	QCOMPARE(working.count(), 2);

	// WaitingPermission -> Running: actively working resumes for tool execution.
	f.fake.send(infoFrame(u"ses_1"_s, u"running"_s));
	QTRY_VERIFY(f.controller.isActivelyWorking());
	QCOMPARE(working.count(), 3);

	// Running -> WaitingQuestion -> Retrying -> Compacting -> Idle.
	f.fake.send(infoFrame(u"ses_1"_s, u"waiting_question"_s));
	QTRY_VERIFY(!f.controller.isActivelyWorking());
	QVERIFY(f.controller.isBusy());
	QCOMPARE(working.count(), 4);

	f.fake.send(infoFrame(u"ses_1"_s, u"retrying"_s));
	QTest::qWait(SettleMs);
	QVERIFY(!f.controller.isActivelyWorking());
	QVERIFY(f.controller.isBusy());
	QCOMPARE(working.count(), 4);

	f.fake.send(infoFrame(u"ses_1"_s, u"compacting"_s));
	QTRY_VERIFY(f.controller.isActivelyWorking());
	QCOMPARE(working.count(), 5);

	f.fake.send(infoFrame(u"ses_1"_s, u"idle"_s));
	QTRY_VERIFY(!f.controller.isActivelyWorking());
	QVERIFY(!f.controller.isBusy());
	QCOMPARE(working.count(), 6);

	// Pending paced text keeps activelyWorking true until the stream drains.
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"u2"_s, u"user"_s, u"Hi"_s, true)));
	f.fake.send(infoFrame(u"ses_1"_s, u"busy"_s));
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"a2"_s, u"assistant"_s, QString(), false)));
	f.fake.send(deltaFrame(u"ses_1"_s, u"a2"_s, 0, QString(200, u'x')));
	f.fake.send(infoFrame(u"ses_1"_s, u"waiting_permission"_s));
	QTRY_VERIFY(f.controller.isBusy());
	QVERIFY(f.controller.isActivelyWorking());
	QTRY_VERIFY(!f.controller.isActivelyWorking());
	QVERIFY(f.controller.isBusy());
}

void TestSessionController::attachSendsLimitAndPaginatesWithHysteresis()
{
	Fixture f;
	f.controller.setMessageWindowSize(50); // pageSize=50, maxResident=100
	constexpr int Total = 200;
	constexpr int StartSeq = 150;
	QJsonArray msgs;
	for(int i = StartSeq; i < Total; ++i)
	{
		msgs.append(messageJson(u"u_%1"_s.arg(i), u"user"_s, u"msg_%1"_s.arg(i), true));
	}
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, msgs},
	                           {u"more_before"_s, true},
	                           {u"total_messages"_s, Total},
	                           {u"start_seq"_s, StartSeq}}}};

	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QCOMPARE(f.fake.requests().last().value(u"limit"_s).toInt(), 50);
	QCOMPARE(f.controller.totalMessages(), Total);
	QCOMPARE(f.controller.loadedStart(), StartSeq);
	QCOMPARE(f.controller.loadedEnd(), Total);
	QVERIFY(f.controller.hasMoreBefore());
	QVERIFY(!f.controller.hasNewer());

	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"messages"_s)
		{
			const int limit = request.value(u"limit"_s).toInt(50);
			if(request.contains(u"before"_s))
			{
				const QString before = request.value(u"before"_s).toString();
				const int beforeSeq = before.mid(2).toInt();
				const int s = std::max(0, beforeSeq - limit);
				QJsonArray payload;
				for(int k = s; k < beforeSeq; ++k)
				{
					payload.append(messageJson(u"u_%1"_s.arg(k), u"user"_s, u"msg_%1"_s.arg(k), true));
				}
				f.fake.respond(request, {{u"messages"_s, payload}, {u"more_before"_s, s > 0}, {u"start_seq"_s, s}, {u"end_seq"_s, beforeSeq}});
				return;
			}
			const int s = static_cast<int>(request.value(u"start_seq"_s).toInteger());
			const int e = std::min(Total, static_cast<int>(request.value(u"end_seq"_s).toInteger()));
			QJsonArray payload;
			for(int k = s; k < e; ++k)
			{
				payload.append(messageJson(u"u_%1"_s.arg(k), u"user"_s, u"msg_%1"_s.arg(k), true));
			}
			f.fake.respond(request, {{u"messages"_s, payload}, {u"more_before"_s, s > 0}, {u"start_seq"_s, s}, {u"end_seq"_s, e}});
			return;
		}
		f.answer(request);
	};

	QSignalSpy evictedSpy(&f.controller, &SessionController::messagesEvicted);
	// First loadOlder -> [100, 200) (100 <= maxResident(100)): no eviction yet.
	QVERIFY(await(f.controller.loadOlder()));
	QCOMPARE(f.controller.loadedStart(), 100);
	QCOMPARE(f.controller.loadedEnd(), 200);
	QCOMPARE(f.controller.model().messageCount(), 100);
	QVERIFY(!f.controller.hasNewer());
	QCOMPARE(evictedSpy.count(), 0);

	// Second loadOlder -> [50, 150) (trims tail [150, 200)).
	QVERIFY(await(f.controller.loadOlder()));
	QCOMPARE(f.controller.loadedStart(), 50);
	QCOMPARE(f.controller.loadedEnd(), 150);
	QCOMPARE(f.controller.model().messageCount(), 100);
	QVERIFY(f.controller.hasNewer());
	QCOMPARE(evictedSpy.count(), 1);
	QCOMPARE(evictedSpy.last().at(0).toStringList().size(), 50);

	// loadNewer -> [100, 200) (trims head [50, 100)).
	QVERIFY(await(f.controller.loadNewer()));
	QCOMPARE(f.controller.loadedStart(), 100);
	QCOMPARE(f.controller.loadedEnd(), 200);
	QVERIFY(!f.controller.hasNewer());
	QCOMPARE(evictedSpy.count(), 2);

	// Detach trims to 1 page (50) at tail.
	QVERIFY(await(f.controller.detach()));
	QCOMPARE(evictedSpy.count(), 3);
	QCOMPARE(evictedSpy.last().at(0).toStringList().size(), 50);
	QCOMPARE(f.controller.loadedStart(), 150);
	QCOMPARE(f.controller.model().messageCount(), 50);
}

void TestSessionController::jumpToMessageInAndOutOfWindowAndJumpToLatest()
{
	Fixture f;
	f.controller.setMessageWindowSize(50);
	constexpr int Total = 200;
	constexpr int StartSeq = 150;
	QJsonArray msgs;
	for(int i = StartSeq; i < Total; ++i)
	{
		msgs.append(messageJson(u"u_%1"_s.arg(i), u"user"_s, u"msg_%1"_s.arg(i), true));
	}
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, msgs},
	                           {u"more_before"_s, true},
	                           {u"total_messages"_s, Total},
	                           {u"start_seq"_s, StartSeq}}}};
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	QSignalSpy jumpSpy(&f.controller, &SessionController::jumpScrollRequested);
	// In-window jump emits jumpScrollRequested without RPC.
	const qsizetype reqCountBefore = f.fake.requests().size();
	QVERIFY(await(f.controller.jumpToMessage(161))); // 1-based -> seq 160
	QCOMPARE(f.fake.requests().size(), reqCountBefore);
	QCOMPARE(jumpSpy.count(), 1);
	QCOMPARE(jumpSpy.last().at(0).toInt(), 160);

	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"messages"_s)
		{
			const int s = static_cast<int>(request.value(u"start_seq"_s).toInteger());
			const int e = std::min(Total, static_cast<int>(request.value(u"end_seq"_s).toInteger()));
			QJsonArray payload;
			for(int k = s; k < e; ++k)
			{
				payload.append(messageJson(u"u_%1"_s.arg(k), u"user"_s, u"msg_%1"_s.arg(k), true));
			}
			f.fake.respond(request, {{u"messages"_s, payload}, {u"more_before"_s, s > 0}, {u"start_seq"_s, s}, {u"end_seq"_s, e}});
			return;
		}
		f.answer(request);
	};

	// Out-of-window jump to 1-based message 21 (seq 20) loads centered window [0, 50).
	QVERIFY(await(f.controller.jumpToMessage(21)));
	QCOMPARE(f.controller.loadedStart(), 0);
	QCOMPARE(f.controller.loadedEnd(), 50);
	QVERIFY(!f.controller.hasMoreBefore());
	QVERIFY(f.controller.hasNewer());
	QCOMPARE(jumpSpy.count(), 2);
	QCOMPARE(jumpSpy.last().at(0).toInt(), 20);

	// jumpToLatest re-attaches and emits jumpScrollRequested(-1).
	QVERIFY(await(f.controller.jumpToLatest()));
	QCOMPARE(f.controller.loadedStart(), StartSeq);
	QCOMPARE(f.controller.loadedEnd(), Total);
	QVERIFY(!f.controller.hasNewer());
	QCOMPARE(jumpSpy.count(), 3);
	QCOMPARE(jumpSpy.last().at(0).toInt(), -1);
}
void TestSessionController::retryNowRequestsBackend()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	bool sawRetryNow = false;
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"retry_now"_s)
		{
			sawRetryNow = true;
			f.fake.respond(request, {{u"retried"_s, true}});
			return;
		}
		f.answer(request);
	};
	const auto res = await(f.controller.retryNow());
	QVERIFY(res && res->has_value());
	QVERIFY((*res)->retried);
	QVERIFY(sawRetryNow);
}

void TestSessionController::runDelayedToolRequestsBackend()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	bool sawRunToolNow = false;
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"run_tool_now"_s)
		{
			sawRunToolNow = true;
			QCOMPARE(request.value(u"session_id"_s).toString(), u"ses_1"_s);
			QCOMPARE(request.value(u"call_id"_s).toString(), u"call_delay_1"_s);
			f.fake.respond(request, {{u"ran"_s, true}});
			return;
		}
		f.answer(request);
	};
	const auto res = await(f.controller.runDelayedTool(u"call_delay_1"_s));
	QVERIFY(res && res->has_value());
	QVERIFY((*res)->ran);
	QVERIFY(sawRunToolNow);
}

void TestSessionController::unlimitedWindowUses100PerPageAndNeverEvicts()
{
	Fixture f;
	f.controller.setMessageWindowSize(0); // unlimited: pageSize = 100, maxResident = 0
	constexpr int Total = 250;
	constexpr int StartSeq = 150;
	QJsonArray msgs;
	for(int i = StartSeq; i < Total; ++i)
	{
		msgs.append(messageJson(u"u_%1"_s.arg(i), u"user"_s, u"msg_%1"_s.arg(i), true));
	}
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, msgs},
	                           {u"more_before"_s, true},
	                           {u"total_messages"_s, Total},
	                           {u"start_seq"_s, StartSeq}}}};

	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QCOMPARE(f.fake.requests().last().value(u"limit"_s).toInt(), 100);
	QCOMPARE(f.controller.model().messageCount(), 100);

	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"messages"_s)
		{
			const int limit = request.value(u"limit"_s).toInt(100);
			QCOMPARE(limit, 100);
			const QString before = request.value(u"before"_s).toString();
			const int beforeSeq = before.mid(2).toInt();
			const int s = std::max(0, beforeSeq - limit);
			QJsonArray payload;
			for(int k = s; k < beforeSeq; ++k)
			{
				payload.append(messageJson(u"u_%1"_s.arg(k), u"user"_s, u"msg_%1"_s.arg(k), true));
			}
			f.fake.respond(request, {{u"messages"_s, payload}, {u"more_before"_s, s > 0}, {u"start_seq"_s, s}, {u"end_seq"_s, beforeSeq}});
			return;
		}
		f.answer(request);
	};

	QSignalSpy evictedSpy(&f.controller, &SessionController::messagesEvicted);
	QVERIFY(await(f.controller.loadOlder()));
	QVERIFY(await(f.controller.loadOlder()));
	QCOMPARE(f.controller.loadedStart(), 0);
	QCOMPARE(f.controller.loadedEnd(), Total);
	QCOMPARE(f.controller.model().messageCount(), Total);
	QCOMPARE(evictedSpy.count(), 0);

	// Detach must not evict when unlimited.
	QVERIFY(await(f.controller.detach()));
	QCOMPARE(f.controller.model().messageCount(), Total);
	QCOMPARE(evictedSpy.count(), 0);
}

void TestSessionController::liveMessagesWhileBrowsingHistoryIncrementTotalOnly()
{
	Fixture f;
	f.controller.setMessageWindowSize(50);
	constexpr int Total = 200;
	QJsonArray msgs;
	for(int i = 0; i < 50; ++i)
	{
		msgs.append(messageJson(u"u_%1"_s.arg(i), u"user"_s, u"msg_%1"_s.arg(i), true));
	}
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, msgs},
	                           {u"more_before"_s, false},
	                           {u"total_messages"_s, Total},
	                           {u"start_seq"_s, 0}}}};
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QVERIFY(f.controller.hasNewer());
	QCOMPARE(f.controller.totalMessages(), 200);
	QCOMPARE(f.controller.loadedEnd(), 50);

	// Live message arriving at the tail while user browses [0, 50) increments totalMessages without mutating the window.
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"u_200"_s, u"user"_s, u"brand new"_s, true)));
	QTRY_COMPARE(f.controller.totalMessages(), 201);
	QCOMPARE(f.controller.loadedEnd(), 50);
	QVERIFY(!f.controller.model().containsMessage(u"u_200"_s));
}

void TestSessionController::offWindowRepeatedMessageAndRemovedAndLoadNewerEnd()
{
	Fixture f;
	f.controller.setMessageWindowSize(50); // pageSize=50, maxResident=100
	QJsonArray msgs;
	for(int i = 0; i < 50; ++i)
	{
		msgs.append(messageJson(u"u_%1"_s.arg(i), u"user"_s, u"msg_%1"_s.arg(i), true));
	}
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, msgs},
	                           {u"more_before"_s, false},
	                           {u"total_messages"_s, 52},
	                           {u"start_seq"_s, 0}}}};
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QVERIFY(f.controller.hasNewer());
	QCOMPARE(f.controller.totalMessages(), 52);
	QCOMPARE(f.controller.loadedEnd(), 50);

	// Repeated MessageEvents for the same off-window id increment totalMessages only once.
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"a_52"_s, u"assistant"_s, QString(), false)));
	QTRY_COMPARE(f.controller.totalMessages(), 53);
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"a_52"_s, u"assistant"_s, u"streaming"_s, false)));
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"a_52"_s, u"assistant"_s, u"done"_s, true)));
	f.fake.send(infoFrame(u"ses_1"_s, u"busy"_s)); // marker handled after the frames above
	QTRY_VERIFY(f.controller.isBusy());
	QCOMPARE(f.controller.totalMessages(), 53);
	QCOMPARE(f.controller.loadedEnd(), 50);
	QVERIFY(!f.controller.model().containsMessage(u"a_52"_s));

	// RemovedEvent for that tracked off-window id decrements totalMessages by 1.
	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"removed"_s}, {u"message_id"_s, u"a_52"_s}}));
	QTRY_COMPARE(f.controller.totalMessages(), 52);
	QCOMPARE(f.controller.loadedEnd(), 50);

	// RemovedEvent for another off-window message while totalMessages > loadedEnd also decrements by 1.
	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"removed"_s}, {u"message_id"_s, u"u_51"_s}}));
	QTRY_COMPARE(f.controller.totalMessages(), 51);
	QCOMPARE(f.controller.loadedEnd(), 50);

	// loadNewer reaching the end converges totalMessages == loadedEnd and clears off-window tracking.
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"messages"_s)
		{
			if(request.contains(u"before"_s))
			{
				const int limit = request.value(u"limit"_s).toInt(50);
				const int beforeSeq = request.value(u"before"_s).toString().mid(2).toInt();
				const int s = std::max(0, beforeSeq - limit);
				QJsonArray payload;
				for(int k = s; k < beforeSeq; ++k)
				{
					payload.append(messageJson(u"u_%1"_s.arg(k), u"user"_s, u"msg_%1"_s.arg(k), true));
				}
				f.fake.respond(request, {{u"messages"_s, payload}, {u"more_before"_s, s > 0}, {u"start_seq"_s, s}, {u"end_seq"_s, beforeSeq}});
				return;
			}
			const int s = static_cast<int>(request.value(u"start_seq"_s).toInteger());
			if(s == 50)
			{
				const QJsonArray payload{messageJson(u"u_50"_s, u"user"_s, u"msg_50"_s, true)};
				f.fake.respond(request, {{u"messages"_s, payload}, {u"more_before"_s, false}, {u"start_seq"_s, 50}, {u"end_seq"_s, 51}});
				return;
			}
			f.fake.respond(request, {{u"messages"_s, QJsonArray()}, {u"more_before"_s, false}, {u"start_seq"_s, s}, {u"end_seq"_s, s}});
			return;
		}
		f.answer(request);
	};
	QVERIFY(await(f.controller.loadNewer()));
	QCOMPARE(f.controller.loadedEnd(), 51);
	QCOMPARE(f.controller.totalMessages(), 51);
	QVERIFY(!f.controller.hasNewer());

	// Now at the live tail, a new message enters the window normally.
	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"u_51_live"_s, u"user"_s, u"live"_s, true)));
	QTRY_COMPARE(f.controller.totalMessages(), 52);
	QCOMPARE(f.controller.loadedEnd(), 52);
	QVERIFY(f.controller.model().containsMessage(u"u_51_live"_s));

	// Tail-evicted messages from loadOlder are recorded in off-window tracking so updates do not double-count.
	QJsonArray tailMsgs;
	for(int i = 100; i < 150; ++i)
	{
		tailMsgs.append(messageJson(u"u_%1"_s.arg(i), u"user"_s, u"msg_%1"_s.arg(i), true));
	}
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, tailMsgs},
	                           {u"more_before"_s, true},
	                           {u"total_messages"_s, 150},
	                           {u"start_seq"_s, 100}}}};
	QVERIFY(await(f.controller.detach()));
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QVERIFY(await(f.controller.loadOlder())); // [50, 150)
	QVERIFY(await(f.controller.loadOlder())); // [0, 100), evicts [100, 150)
	QCOMPARE(f.controller.loadedStart(), 0);
	QCOMPARE(f.controller.loadedEnd(), 100);
	QVERIFY(f.controller.hasNewer());

	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"u_149"_s, u"user"_s, u"msg_149_updated"_s, true)));
	f.fake.send(infoFrame(u"ses_1"_s, u"busy"_s));
	QTRY_VERIFY(f.controller.isBusy());
	QCOMPARE(f.controller.totalMessages(), 150);

	f.fake.send(eventFrame(u"ses_1"_s, {{u"type"_s, u"removed"_s}, {u"message_id"_s, u"u_149"_s}}));
	QTRY_COMPARE(f.controller.totalMessages(), 149);

	// Empty loadNewer response clamps totalMessages down to loadedEnd.
	QVERIFY(await(f.controller.loadNewer()));
	QCOMPARE(f.controller.totalMessages(), 100);
	QVERIFY(!f.controller.hasNewer());
}

void TestSessionController::preservesLastCompactionSeqAcrossJumpAndOffWindowCompaction()
{
	Fixture f;
	f.controller.setMessageWindowSize(4); // pageSize=4, maxResident=8

	auto makeCompactionJson = [](const QString& id, const QString& text) {
		QJsonObject msg = messageJson(id, u"user"_s, text, true);
		msg[u"source"_s] = QJsonObject{{u"kind"_s, u"compaction"_s}};
		return msg;
	};

	constexpr int Total = 12;
	constexpr int StartSeq = 8;
	QJsonArray tailMsgs;
	for(int i = StartSeq; i < Total; ++i)
	{
		tailMsgs.append(i == 9 ? makeCompactionJson(u"c_9"_s, u"summary 9"_s)
		                       : messageJson(u"u_%1"_s.arg(i), u"user"_s, u"msg_%1"_s.arg(i), true));
	}
	// Legacy backend: no last_compaction_seq field in snapshot.
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, tailMsgs},
	                           {u"more_before"_s, true},
	                           {u"total_messages"_s, Total},
	                           {u"start_seq"_s, StartSeq}}}};

	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QVERIFY(f.controller.model().lastCompactionSeq().has_value());
	QCOMPARE(*f.controller.model().lastCompactionSeq(), quint64(9));
	QVERIFY(roleOf(f.controller.model(), 0, ConversationModel::StaleRole).toBool());
	QVERIFY(roleOf(f.controller.model(), 1, ConversationModel::ContextStartRole).toBool());
	QVERIFY(!roleOf(f.controller.model(), 2, ConversationModel::StaleRole).toBool());

	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"messages"_s)
		{
			const int s = static_cast<int>(request.value(u"start_seq"_s).toInteger());
			const int e = std::min(Total, static_cast<int>(request.value(u"end_seq"_s).toInteger()));
			QJsonArray payload;
			for(int k = s; k < e; ++k)
			{
				payload.append(k == 9 ? makeCompactionJson(u"c_9"_s, u"summary 9"_s)
				                      : messageJson(u"u_%1"_s.arg(k), u"user"_s, u"msg_%1"_s.arg(k), true));
			}
			f.fake.respond(request, {{u"messages"_s, payload}, {u"more_before"_s, s > 0}, {u"start_seq"_s, s}, {u"end_seq"_s, e}});
			return;
		}
		f.answer(request);
	};

	// Jumping to [0, 4) replaces the window via m_feed.reset, preserving lastCompactionSeq=9.
	QVERIFY(await(f.controller.jumpToMessage(1)));
	QCOMPARE(f.controller.loadedStart(), 0);
	QCOMPARE(f.controller.loadedEnd(), 4);
	QVERIFY(f.controller.model().lastCompactionSeq().has_value());
	QCOMPARE(*f.controller.model().lastCompactionSeq(), quint64(9));
	for(int row = 0; row < contentRowCount(f.controller.model()); ++row)
	{
		QVERIFY(roleOf(f.controller.model(), row, ConversationModel::StaleRole).toBool());
	}

	// Off-window compaction MessageEvent advances lastCompactionSeq to totalMessages - 1.
	f.fake.send(messageFrame(u"ses_1"_s, makeCompactionJson(u"c_12"_s, u"summary 12"_s)));
	QTRY_COMPARE(f.controller.totalMessages(), 13);
	QVERIFY(f.controller.model().lastCompactionSeq().has_value());
	QCOMPARE(*f.controller.model().lastCompactionSeq(), quint64(12));
	for(int row = 0; row < contentRowCount(f.controller.model()); ++row)
	{
		QVERIFY(roleOf(f.controller.model(), row, ConversationModel::StaleRole).toBool());
	}

	// Snapshot with server-provided last_compaction_seq outside the attached tail window.
	QJsonArray newerTail;
	for(int i = 12; i < 16; ++i)
	{
		newerTail.append(messageJson(u"u_%1"_s.arg(i), u"user"_s, u"msg_%1"_s.arg(i), true));
	}
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, newerTail},
	                           {u"more_before"_s, true},
	                           {u"total_messages"_s, 16},
	                           {u"start_seq"_s, 12},
	                           {u"last_compaction_seq"_s, 10}}}};
	QVERIFY(await(f.controller.detach()));
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	QVERIFY(f.controller.model().lastCompactionSeq().has_value());
	QCOMPARE(*f.controller.model().lastCompactionSeq(), quint64(10));
	for(int row = 0; row < contentRowCount(f.controller.model()); ++row)
	{
		QVERIFY(!roleOf(f.controller.model(), row, ConversationModel::StaleRole).toBool());
	}

	QVERIFY(await(f.controller.jumpToMessage(1)));
	QVERIFY(f.controller.model().lastCompactionSeq().has_value());
	QCOMPARE(*f.controller.model().lastCompactionSeq(), quint64(10));
	for(int row = 0; row < contentRowCount(f.controller.model()); ++row)
	{
		QVERIFY(roleOf(f.controller.model(), row, ConversationModel::StaleRole).toBool());
	}
}

void TestSessionController::locateAndJumpResolvesInWindowAndOlderMeta()
{
	Fixture f;
	f.controller.setMessageWindowSize(10);
	constexpr int Total = 30;
	constexpr int StartSeq = 20;

	const auto toolMsg = [](const QString& id, const QString& toolName, const QJsonObject& meta, const QString& output) {
		return QJsonObject{{u"id"_s, id},
		                   {u"role"_s, u"assistant"_s},
		                   {u"time"_s, 1},
		                   {u"time_end"_s, 2},
		                   {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
		                   {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"tool"_s},
		                                                      {u"call_id"_s, u"call_"_s + id},
		                                                      {u"name"_s, toolName},
		                                                      {u"input"_s, QJsonObject{}},
		                                                      {u"state"_s, u"done"_s},
		                                                      {u"output"_s, output},
		                                                      {u"meta"_s, meta},
		                                                      {u"time"_s, 1}}}}};
	};

	QList<QJsonObject> all;
	QJsonArray layoutMetas;
	for(int i = 0; i < Total; ++i)
	{
		QJsonObject msg;
		QString partTool;
		if(i == 2)
		{
			partTool = u"create_session"_s;
			msg = toolMsg(u"m_2"_s, partTool, QJsonObject{{u"session_id"_s, u"ses_child_target"_s}}, u"Created"_s);
		}
		else if(i == 4)
		{
			partTool = u"send_message"_s;
			msg = toolMsg(u"m_4"_s, partTool, QJsonObject{{u"message_id"_s, u"peer_old_target"_s}}, u"Delivered"_s);
		}
		else if(i == 16)
		{
			partTool = u"send_message"_s;
			msg = toolMsg(u"m_16"_s, partTool, QJsonObject{{u"message_id"_s, u"peer_other"_s}}, u"Delivered"_s);
		}
		else if(i == 25)
		{
			partTool = u"send_message"_s;
			msg = toolMsg(u"m_25"_s, partTool, QJsonObject{{u"message_id"_s, u"peer_in_win"_s}}, u"Delivered"_s);
		}
		else
		{
			msg = messageJson(u"m_%1"_s.arg(i), i % 2 == 0 ? u"user"_s : u"assistant"_s, u"body_%1"_s.arg(i), true);
		}
		all.append(msg);
		if(i < StartSeq)
		{
			QJsonObject partMeta{{u"kind"_s, partTool.isEmpty() ? u"text"_s : u"tool"_s}};
			if(!partTool.isEmpty())
			{
				partMeta.insert(u"tool"_s, partTool);
			}
			layoutMetas.append(QJsonObject{{u"seq"_s, i},
			                               {u"id"_s, msg.value(u"id"_s)},
			                               {u"role"_s, msg.value(u"role"_s)},
			                               {u"parts"_s, QJsonArray{partMeta}}});
		}
	}
	QJsonArray tail;
	for(int i = StartSeq; i < Total; ++i)
	{
		tail.append(all.at(i));
	}
	f.snapshot = {{u"snapshot"_s,
	               QJsonObject{{u"info"_s, infoJson(u"ses_1"_s, u"idle"_s)},
	                           {u"messages"_s, tail},
	                           {u"more_before"_s, true},
	                           {u"total_messages"_s, Total},
	                           {u"start_seq"_s, StartSeq},
	                           {u"layout_metas"_s, layoutMetas}}}};
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));

	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"messages"_s)
		{
			const int s = static_cast<int>(request.value(u"start_seq"_s).toInteger());
			const int e = std::min(Total, static_cast<int>(request.value(u"end_seq"_s).toInteger()));
			const int limit = request.value(u"limit"_s).toInt(10);
			const int clampedEnd = std::min(e, s + std::max(1, limit));
			QJsonArray payload;
			for(int k = s; k < clampedEnd; ++k)
			{
				payload.append(all.at(k));
			}
			f.fake.respond(request, {{u"messages"_s, payload}, {u"more_before"_s, s > 0}, {u"start_seq"_s, s}, {u"end_seq"_s, clampedEnd}});
			return;
		}
		f.answer(request);
	};

	QSignalSpy jumpSpy(&f.controller, &SessionController::jumpScrollRequested);
	// 1. In-window messageId & toolMatchKind resolve without RPC.
	const qsizetype reqBefore = f.fake.requests().size();
	QVERIFY(await(f.controller.locateAndJump({.messageId = u"m_24"_s})));
	QCOMPARE(f.fake.requests().size(), reqBefore);
	QCOMPARE(jumpSpy.last().at(0).toInt(), 24);
	QVERIFY(await(f.controller.locateAndJump({.toolMatchKind = u"peer_msg"_s, .toolMatchNeedle = u"peer_in_win"_s})));
	QCOMPARE(f.fake.requests().size(), reqBefore);
	QCOMPARE(jumpSpy.last().at(0).toInt(), 25);

	// 2. Off-window peer_msg probes m_olderMeta and jumps to seq 4.
	QVERIFY(await(f.controller.locateAndJump({.toolMatchKind = u"peer_msg"_s, .toolMatchNeedle = u"peer_old_target"_s})));
	QCOMPARE(jumpSpy.last().at(0).toInt(), 4);
	QVERIFY(f.controller.model().containsMessage(u"m_4"_s));

	// 3. Off-window messageId and spawn_child resolve via m_olderMeta too.
	QVERIFY(await(f.controller.locateAndJump({.messageId = u"m_7"_s})));
	QCOMPARE(jumpSpy.last().at(0).toInt(), 7);
	QVERIFY(await(f.controller.locateAndJump({.toolMatchKind = u"spawn_child"_s, .toolMatchNeedle = u"ses_child_target"_s})));
	QCOMPARE(jumpSpy.last().at(0).toInt(), 2);
}

void TestSessionController::readOnlyForcesBackgroundAttachAndRejectsWrites()
{
	FakeBackend roFake;
	roFake.onHello = [&](const QJsonObject& hello) { roFake.respondHello(hello, proto::ProtocolVersion, true); };
	roFake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"attach"_s)
		{
			roFake.respond(request, snapshotJson(u"ses_1"_s, u"idle"_s, {messageJson(u"u1"_s, u"user"_s, u"Hello"_s, true)}));
		}
	};
	Backend roBackend(Backend::Source(Backend::Mode::Remote{{roFake.url(), u"obs"_s}}), u"/work"_s);
	SessionController roCtrl(roBackend);
	roBackend.start();
	QTRY_COMPARE(roBackend.state(), Backend::State::Connected);
	QVERIFY(roCtrl.isReadOnly());

	QVERIFY(await(roCtrl.attach(u"ses_1"_s, true)));
	QVERIFY(!roCtrl.isForeground());
	QCOMPARE(roFake.requests().last().value(u"op"_s).toString(), u"attach"_s);
	QCOMPARE(roFake.requests().last().value(u"foreground"_s).toBool(), false);

	const qsizetype countAfterAttach = roFake.requests().size();
	const auto promptRes = await(roCtrl.send(u"hi"_s));
	QVERIFY(promptRes && !promptRes->has_value() && promptRes->error().code == u"read_only"_s);
	const auto abortRes = await(roCtrl.abort());
	QVERIFY(abortRes && !abortRes->has_value() && abortRes->error().code == u"read_only"_s);
	const auto permRes = await(roCtrl.permissionReply(u"c1"_s, true, false));
	QVERIFY(permRes && !permRes->has_value() && permRes->error().code == u"read_only"_s);
	const auto qRes = await(roCtrl.questionReply(u"c1"_s, std::nullopt));
	QVERIFY(qRes && !qRes->has_value() && qRes->error().code == u"read_only"_s);
	QCOMPARE(roFake.requests().size(), countAfterAttach);

	roFake.socket()->close();
	QTRY_COMPARE_WITH_TIMEOUT(roFake.requests().count(), countAfterAttach + 2, ReconnectTimeoutMs); // hello + reattach
	QCOMPARE(roFake.requests().last().value(u"op"_s).toString(), u"attach"_s);
	QCOMPARE(roFake.requests().last().value(u"foreground"_s).toBool(), false);
	roBackend.shutdown();
}

void TestSessionController::observerSnapshotThenBarrierAndReset_data()
{
	QTest::addColumn<bool>("early");
	QTest::addColumn<bool>("reconnect");
	QTest::newRow("before-first-reply") << true << false;
	QTest::newRow("first-attach") << false << false;
	QTest::newRow("reattach") << false << true;
}

void TestSessionController::observerSnapshotThenBarrierAndReset()
{
	QFETCH(bool, early);
	QFETCH(bool, reconnect);
	Fixture f(true);
	QVERIFY(f.controller.isReadOnly());
	const QString sid = u"ses_1"_s;
	const auto observerAttached = [&] {
		const auto request = f.fake.requests().last();
		return request.value(u"op"_s).toString() == u"attach" && request.value(u"session_id"_s).toString() == sid
		       && request.value(u"foreground"_s).isBool() && !request.value(u"foreground"_s).toBool() && !request.contains(u"goal"_s)
		       && f.controller.isReadOnly() && f.controller.isAttached() && !f.controller.isForeground();
	};
	if(reconnect)
	{
		f.snapshot = snapshotJson(sid, u"idle"_s, {messageJson(u"old"_s, u"user"_s, u"Previous"_s, true)});
		const auto first = await(f.controller.attach(sid));
		QVERIFY(first && first->has_value());
		QVERIFY(observerAttached());
		QVERIFY(f.controller.model().containsMessage(u"old"_s));
	}

	const auto kept = messageJson(u"keep"_s, u"user"_s, u"Keep"_s, true);
	const auto removed = messageJson(u"drop"_s, u"assistant"_s, u"Drop"_s, true);
	const auto queued = messageJson(u"q"_s, u"user"_s, u"Queued"_s, false);
	f.snapshot = snapshotJson(sid, u"idle"_s, {kept, removed});
	auto snapshot = f.snapshot.value(u"snapshot"_s).toObject();
	snapshot[u"queued"_s] = QJsonArray{queued};
	snapshot[u"start_seq"_s] = 1;
	snapshot[u"total_messages"_s] = 3;
	snapshot[u"more_before"_s] = true;
	f.snapshot[u"snapshot"_s] = snapshot;
	// Reproduce the read-only Attach warning from 1b806d29, not a captured frame.
	const QString conflict = u"保存冲突，本次更改仅在内存。请先复制未保存内容，勿关闭或更新。"_s;
	const QString barrier = u"历史记录损坏，已保留原记录。模型只使用损坏处之后的上下文，较早消息仍可向上翻阅。"_s;
	const QString warning = conflict + u'\n' + barrier;
	const auto matchesRaw = [&](const QString& text) {
		return text.split(u'\n', Qt::KeepEmptyParts) == QStringList{conflict, barrier};
	};
	QVERIFY(matchesRaw(warning));
	QVERIFY(!matchesRaw(conflict + barrier));
	QVERIFY(!matchesRaw(conflict + u' ' + barrier));
	QVERIFY(!matchesRaw(conflict + u"\\n"_s + barrier));
	QVERIFY(!matchesRaw(conflict + u"\r\n"_s + barrier));
	QVERIFY(!matchesRaw(conflict + u"\n\n"_s + barrier));
	QVERIFY(!matchesRaw(barrier + u'\n' + conflict));
	QVERIFY(!matchesRaw(warning.chopped(1)));

	const auto error = eventFrame(sid, {{u"type"_s, u"error"_s}, {u"text"_s, warning}});
	const auto reset = eventFrame(sid, {{u"type"_s, u"reset"_s}, {u"messages"_s, QJsonArray{kept}},
	                                    {u"start_seq"_s, 1}, {u"total_messages"_s, 2}, {u"more_before"_s, true}});
	const auto drained = eventFrame(sid, {{u"type"_s, u"queue"_s}, {u"messages"_s, QJsonArray()}});
	QSignalSpy errors(&f.controller, &SessionController::errorReported);
	QSignalSpy failures(&f.controller, &SessionController::reattachFailed);
	QJsonObject held;
	const auto clearCallback = qScopeGuard([&f] { f.fake.onRequest = {}; });
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"attach")
		{
			if(early) // Old order: no subscription yet and no replay after adoption.
			{
				f.fake.send(error);
				f.fake.send(reset);
				f.fake.send(drained);
			}
			f.answer(request);
			if(!early)
			{
				f.fake.send(error);
			}
			f.fake.send(infoFrame(sid, u"busy"_s));
		}
		else if(request.value(u"op"_s).toString() == u"messages" && held.isEmpty())
		{
			held = request;
		}
	};
	if(reconnect)
	{
		f.fake.socket()->close();
	}
	else
	{
		const auto attached = await(f.controller.attach(sid));
		QVERIFY(attached && attached->has_value());
	}
	QTRY_VERIFY_WITH_TIMEOUT(f.controller.isBusy(), ReconnectTimeoutMs);
	QStringList expectedOps{u"hello"_s, u"attach"_s};
	if(reconnect)
	{
		expectedOps << u"hello"_s << u"attach"_s;
	}
	QVERIFY(f.ops() == expectedOps);
	QVERIFY(observerAttached());
	QCOMPARE(failures.count(), 0);
	QVERIFY(f.controller.model().containsMessage(u"keep"_s));
	QVERIFY(!f.controller.model().containsMessage(u"old"_s));
	QVERIFY(f.controller.model().containsMessage(u"drop"_s));
	QCOMPARE(f.controller.totalMessages(), 3);
	const auto queueIntact = [&] {
		const auto& queue = f.controller.queued();
		if(queue.size() != 1 || queue.first().id != queued.value(u"id"_s).toString() || queue.first().parts.size() != 1)
		{
			return false;
		}
		const auto* text = std::get_if<proto::TextPart>(&queue.first().parts.first());
		return text && text->text == u"Queued";
	};
	QVERIFY(queueIntact());
	const auto errorCount = [](const QStringList& rows) {
		return std::count_if(rows.cbegin(), rows.cend(), [](const QString& row) { return row.startsWith(u"error:"_s); });
	};
	if(early)
	{
		QCOMPARE(errors.count(), 0);
		QVERIFY(f.controller.model().tailError().isEmpty());
		QCOMPARE(errorCount(render(f.controller.model())), 0);
		return;
	}
	const auto warningIntact = [&] {
		const auto& model = f.controller.model();
		const auto rows = render(model);
		return errors.count() == 1 && matchesRaw(errors.first().first().toString()) && matchesRaw(model.tailError())
		       && errorCount(rows) == 1 && rows.endsWith(u"error:"_s + warning);
	};
	QVERIFY(warningIntact());

	f.olderPage = {messageJson(u"late"_s, u"user"_s, u"Late"_s, true)};
	auto task = f.controller.loadOlder();
	// On an early assertion failure close the client (failPending) before dropping the task.
	auto cancelPage = qScopeGuard([&f] { f.backend.shutdown(); });
	QTRY_VERIFY(!held.isEmpty());
	expectedOps << u"messages"_s;
	QVERIFY(f.ops() == expectedOps);
	QVERIFY(held.value(u"id"_s).toInteger() > 0 && held.value(u"session_id"_s).toString() == sid);
	QVERIFY(held.value(u"before"_s).toString() == u"keep" && f.controller.isLoadingOlder());

	// Alternate Info markers so each assertion observes just one more frame of interest.
	const auto resetWindow = [&] {
		return !f.controller.isLoadingOlder() && f.controller.hasMoreBefore() && f.controller.loadedStart() == 1
		       && f.controller.totalMessages() == 2 && f.controller.model().containsMessage(u"keep"_s)
		       && !f.controller.model().containsMessage(u"drop"_s);
	};
	f.fake.send(reset);
	f.fake.send(infoFrame(sid, u"idle"_s));
	QTRY_VERIFY(!f.controller.isBusy());
	QVERIFY(resetWindow());
	QVERIFY(queueIntact());
	QVERIFY(warningIntact());

	f.fake.send(drained);
	f.fake.send(infoFrame(sid, u"busy"_s));
	QTRY_VERIFY(f.controller.isBusy());
	QVERIFY(resetWindow());
	QVERIFY(f.controller.queued().isEmpty());
	QVERIFY(warningIntact());

	// Keep the same first id so only the page generation rejects this answer.
	f.answer(held);
	f.fake.send(infoFrame(sid, u"idle"_s));
	// For this page only, shut down early if its reply goes missing.
	QTimer deadline;
	deadline.setSingleShot(true);
	connect(&deadline, &QTimer::timeout, &f.backend, &Backend::shutdown);
	deadline.start(AwaitTimeout - std::chrono::seconds(1));
	const auto page = await(std::move(task));
	deadline.stop();
	QVERIFY(page && page->has_value());
	cancelPage.dismiss();
	QTRY_VERIFY(!f.controller.isBusy());
	QVERIFY(f.ops() == expectedOps);
	QCOMPARE(failures.count(), 0);
	QVERIFY(warningIntact());
	QVERIFY(!f.controller.isLoadingOlder() && f.controller.hasMoreBefore());
	QCOMPARE(f.controller.loadedStart(), 1);
	QCOMPARE(f.controller.totalMessages(), 2);
	QVERIFY(f.controller.model().containsMessage(u"keep"_s));
	QVERIFY(!f.controller.model().containsMessage(u"drop"_s));
	QVERIFY(!f.controller.model().containsMessage(u"late"_s));
	QVERIFY(f.controller.queued().isEmpty());
}

void TestSessionController::streamingPendingChangesDoNotEmitSpuriousTurnSignals()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s)));
	f.fake.send(infoFrame(u"ses_1"_s, u"busy"_s));
	QTRY_VERIFY(f.controller.isBusy());
	QVERIFY(f.controller.isTurnInProgress());
	QVERIFY(f.controller.isActivelyWorking());

	QSignalSpy turnSpy(&f.controller, &SessionController::turnInProgressChanged);
	QSignalSpy workingSpy(&f.controller, &SessionController::activelyWorkingChanged);

	f.fake.send(messageFrame(u"ses_1"_s, messageJson(u"a2"_s, u"assistant"_s, QString(), false)));
	f.fake.send(deltaFrame(u"ses_1"_s, u"a2"_s, 0, u"Hello "_s));
	QTRY_VERIFY(f.controller.model().partText(u"a2"_s, 0) == u"Hello "_s);
	f.fake.send(deltaFrame(u"ses_1"_s, u"a2"_s, 0, u"world"_s));
	QTRY_VERIFY(f.controller.model().partText(u"a2"_s, 0) == u"Hello world"_s);
	QTest::qWait(SettleMs);

	QCOMPARE(turnSpy.count(), 0);
	QCOMPARE(workingSpy.count(), 0);
	QVERIFY(f.controller.isTurnInProgress());
	QVERIFY(f.controller.isActivelyWorking());
}

void TestSessionController::staleAttachDoesNotAdoptOrOverwriteState()
{
	Fixture f;
	QList<QJsonObject> heldAttaches;
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"attach"_s)
		{
			heldAttaches.append(request);
			return;
		}
		f.answer(request);
	};

	// 1. Stale attach reply is ignored before adopt when stillCurrent becomes false.
	QSignalSpy infoSpy(&f.controller, &SessionController::infoChanged);
	bool current = true;
	auto staleTask = f.controller.attach(u"ses_1"_s, true, std::nullopt, [&current] { return current; });
	QTRY_COMPARE(heldAttaches.size(), 1);
	QVERIFY(f.controller.isAttaching());
	current = false;
	f.fake.respond(heldAttaches.takeFirst(), f.snapshot);
	const auto staleResult = await(std::move(staleTask));
	QVERIFY(staleResult && staleResult->has_value());
	QVERIFY(!f.controller.isAttaching());
	QVERIFY(!f.controller.isAttached());
	QVERIFY(!f.controller.hasSession());
	QCOMPARE(contentRowCount(f.controller.model()), 0);
	QCOMPARE(infoSpy.count(), 0);

	// 2. Two overlapping attaches finishing in reverse order keep the newer snapshot.
	const QJsonObject oldSnap = snapshotJson(u"ses_1"_s, u"idle"_s, {messageJson(u"u_old"_s, u"user"_s, u"Stale"_s, true)});
	const QJsonObject newSnap = snapshotJson(u"ses_1"_s, u"idle"_s, {messageJson(u"u_new"_s, u"user"_s, u"Fresh"_s, true)});
	auto firstTask = f.controller.attach(u"ses_1"_s, true);
	auto secondTask = f.controller.attach(u"ses_1"_s, true);
	QTRY_COMPARE(heldAttaches.size(), 2);
	QVERIFY(f.controller.isAttaching());
	f.fake.respond(heldAttaches.takeLast(), newSnap);
	const auto secondResult = await(std::move(secondTask));
	QVERIFY(secondResult && secondResult->has_value());
	QVERIFY(f.controller.isAttached());
	QVERIFY(f.controller.isAttaching()); // firstTask is still in flight
	QCOMPARE(render(f.controller.model()), (QStringList{u"user:Fresh"_s}));
	f.fake.respond(heldAttaches.takeFirst(), oldSnap);
	const auto firstResult = await(std::move(firstTask));
	QVERIFY(firstResult && firstResult->has_value());
	QVERIFY(!f.controller.isAttaching());
	QVERIFY(f.controller.isAttached());
	QCOMPARE(render(f.controller.model()), (QStringList{u"user:Fresh"_s}));

	// 3. Stale attach failure after detach neither resurrects nor mutates the controller.
	bool stillValid = true;
	auto failTask = f.controller.attach(u"ses_1"_s, true, std::nullopt, [&stillValid] { return stillValid; });
	QTRY_COMPARE(heldAttaches.size(), 1);
	QVERIFY(await(f.controller.detach()));
	stillValid = false;
	f.fake.fail(heldAttaches.takeFirst(), u"stale failure"_s);
	const auto failResult = await(std::move(failTask));
	QVERIFY(failResult && !failResult->has_value());
	QVERIFY(!f.controller.isAttached());
	QVERIFY(!f.controller.isAttaching());
}

void TestSessionController::backgroundInvalidatesInFlightForegroundAttach()
{
	Fixture f;
	QVERIFY(await(f.controller.attach(u"ses_1"_s, false)));
	QVERIFY(f.controller.isAttached());
	QVERIFY(!f.controller.isForeground());

	QList<QJsonObject> heldAttaches;
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"attach"_s)
		{
			heldAttaches.append(request);
			return;
		}
		f.answer(request);
	};

	auto promoteTask = f.controller.attach(u"ses_1"_s, true);
	QTRY_COMPARE(heldAttaches.size(), 1);
	QVERIFY(f.controller.isAttaching());
	QVERIFY(f.controller.isAttachingCurrent());

	QVERIFY(await(f.controller.background()));
	QVERIFY(f.controller.isAttached());
	QVERIFY(!f.controller.isForeground());
	QVERIFY(!f.controller.isAttachingCurrent());

	f.fake.respond(heldAttaches.takeFirst(), f.snapshot);
	const auto promoteResult = await(std::move(promoteTask));
	QVERIFY(promoteResult && promoteResult->has_value());
	QVERIFY(f.controller.isAttached());
	QVERIFY(!f.controller.isForeground());
	QVERIFY(!f.controller.isAttaching());
}

QTEST_GUILESS_MAIN(TestSessionController)
#include "tst_session_controller.moc"
