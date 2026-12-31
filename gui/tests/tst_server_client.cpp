#include "client/server_client.h"
#include "coro_test.h"
#include "fake_backend.h"

#include <QJsonArray>
#include <QScopeGuard>
#include <QSignalSpy>
#include <QtTest>

#include <algorithm>
#include <mutex>

using namespace Qt::StringLiterals;
using namespace std::chrono_literals;
using namespace refgui;
using namespace refgui::client;
using refgui::test::await;
using refgui::test::FakeBackend;
using refgui::test::FakeServerVersion;
using refgui::test::sessionInfoJson;

namespace
{

constexpr auto OpenTimeout = 2000ms;
constexpr auto DropTimeout = 3000ms; // several times the heartbeat deadAfter of the test
constexpr auto WatchPeriod = 700ms;  // longer than deadAfter so answered pings must keep the link alive

QJsonObject promptResult(const QString& messageId)
{
	return {{u"queued"_s, false}, {u"message_id"_s, messageId}};
}

// A minimal attach result: one empty session.
QJsonObject attachResult()
{
	const QJsonObject info = sessionInfoJson(u"ses_1"_s, {.name = u"one"_s, .cwd = u"/tmp"_s, .attached = 1});
	return {{u"snapshot"_s,
	         QJsonObject{{u"info"_s, info}, {u"messages"_s, QJsonArray()}, {u"pending_permissions"_s, QJsonArray()}}}};
}

QJsonObject toastFrame(const QString& text)
{
	return {{u"kind"_s, u"toast"_s}, {u"level"_s, u"info"_s}, {u"text"_s, text}};
}

struct FrameDiagnostics
{
	int nonObject = 0;
	int unknown = 0;
	int malformed = 0;
	bool unexpected = false;
};

std::mutex diagnosticMutex;
FrameDiagnostics diagnostics;
QtMessageHandler previousHandler = nullptr;

void captureFrameDiagnostic(QtMsgType type, const QMessageLogContext& context, const QString& message)
{
	QtMessageHandler forward;
	{
		const std::lock_guard lock(diagnosticMutex);
		if(context.category && QLatin1StringView(context.category) == "refgui.client"_L1)
		{
			if(type != QtWarningMsg) diagnostics.unexpected = true;
			else if(message == "frame is not a JSON object"_L1) ++diagnostics.nonObject;
			else if(message == "ignoring unknown frame"_L1) ++diagnostics.unknown;
			else if(message == "malformed frame"_L1) ++diagnostics.malformed;
			else diagnostics.unexpected = true;
			return;
		}
		forward = previousHandler;
	}
	if(forward) forward(type, context, message);
}

} // namespace

class TestServerClient : public QObject
{
	Q_OBJECT

private:
	Result<proto::HelloResult> open(ServerClient& client, const FakeBackend& backend)
	{
		return await(client.open({.url = backend.url(), .token = u"secret"_s}, u"/work"_s, OpenTimeout)).value();
	}

private slots:
	void helloCarriesTokenAndVersion()
	{
		FakeBackend backend;
		ServerClient client;

		const auto hello = open(client, backend);

		QVERIFY(hello.has_value());
		QCOMPARE(hello->protocol, proto::ProtocolVersion);
		QCOMPARE(hello->serverVersion, FakeServerVersion);
		const QJsonObject sent = backend.requests().first();
		QCOMPARE(sent.value(u"op"_s).toString(), u"hello"_s);
		QCOMPARE(sent.value(u"version"_s).toInt(), proto::ProtocolVersion);
		QCOMPARE(sent.value(u"token"_s).toString(), u"secret"_s);
		QCOMPARE(sent.value(u"cwd"_s).toString(), u"/work"_s);
		QVERIFY(client.isOpen());
	}

	void rejectedHelloIsAnError()
	{
		FakeBackend backend;
		backend.onHello = [&](const QJsonObject& hello) { backend.fail(hello, u"invalid or missing token"_s); };
		ServerClient client;

		const auto hello = open(client, backend);

		QVERIFY(!hello.has_value());
		QCOMPARE(hello.error().message, u"invalid or missing token"_s);
		QVERIFY(!client.isOpen());
	}

	void unreachableBackendIsAnError()
	{
		ServerClient client;
		const auto hello = await(client.open({.url = QUrl(u"ws://127.0.0.1:1/"_s)}, u"/work"_s, OpenTimeout)).value();
		QVERIFY(!hello.has_value());
		QVERIFY(!hello.error().message.isEmpty());
		QTest::failOnWarning();
		client.close();
		client.close();
		QVERIFY(!client.isOpen());
	}

	void responsesAreMatchedToRequestsById()
	{
		FakeBackend backend;
		QList<QJsonObject> received;
		backend.onRequest = [&](const QJsonObject& request) {
			received.append(request);
			if(received.size() < 2)
			{
				return;
			}
			// Answer in the opposite order.
			backend.respond(received.at(1), promptResult(u"msg_for_second"_s));
			backend.respond(received.at(0), promptResult(u"msg_for_first"_s));
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		std::optional<Result<proto::PromptResult>> first;
		std::optional<Result<proto::PromptResult>> second;
		// Parameters, not captures: the closure of a coroutine lambda is gone after the call.
		const auto prompt = [](ServerClient& to, QString text, std::optional<Result<proto::PromptResult>>& out) -> QCoro::Task<> {
			out = co_await to.prompt(u"ses_1"_s, std::move(text));
		};
		prompt(client, u"one"_s, first);
		prompt(client, u"two"_s, second);
		QTRY_VERIFY(first && second);

		QCOMPARE((*first)->messageId, u"msg_for_first"_s);
		QCOMPARE((*second)->messageId, u"msg_for_second"_s);
	}

	void malformedResponseFinishesOnlyItsRequest_data()
	{
		QTest::addColumn<QJsonObject>("fields");
		QTest::addColumn<bool>("rejected");
		QTest::newRow("array") << QJsonObject{{u"ok"_s, true}, {u"result"_s, QJsonArray{}}} << false;
		QTest::newRow("string-ok") << QJsonObject{{u"ok"_s, u"true"_s}} << false;
		QTest::newRow("missing-ok") << QJsonObject{{u"code"_s, u"invalid_reset"_s}} << false;
		QTest::newRow("null-ok") << QJsonObject{{u"ok"_s, QJsonValue::Null}, {u"code"_s, u"invalid_reset"_s}} << false;
		QTest::newRow("invalid-error") << QJsonObject{{u"ok"_s, false}, {u"error"_s, true}} << false;
		QTest::newRow("invalid-code") << QJsonObject{{u"ok"_s, false}, {u"code"_s, 1}} << false;
		QTest::newRow("mixed-failure") << QJsonObject{{u"ok"_s, false}, {u"result"_s, promptResult(u"bad"_s)}} << false;
		for(const auto& code : {u"attachment_missing"_s, u"attachment_damaged"_s})
		{
			QJsonObject failure{{u"ok"_s, false}, {u"code"_s, code}, {u"error"_s, u"rejected"_s},
			                    {u"result"_s, QJsonObject{{u"image"_s, QJsonObject{}}}}};
			QTest::addRow("mixed-%s", qPrintable(code)) << failure << false;
			failure.insert(u"result"_s, QJsonValue::Null);
			QTest::addRow("rejected-%s", qPrintable(code)) << failure << true;
		}
		QTest::newRow("mixed-success") << QJsonObject{{u"ok"_s, true}, {u"result"_s, promptResult(u"bad"_s)},
		                                           {u"error"_s, u"bad"_s}} << false;
		QTest::newRow("future-code") << QJsonObject{{u"ok"_s, false}, {u"error"_s, u"rejected"_s},
		                                         {u"code"_s, u"config_future"_s}} << true;
		QTest::newRow("no-code") << QJsonObject{{u"ok"_s, false}, {u"error"_s, u"bad"_s}} << true;
		QTest::newRow("no-reason") << QJsonObject{{u"ok"_s, false}} << true;
	}

	void malformedResponseFinishesOnlyItsRequest()
	{
		QFETCH(QJsonObject, fields);
		QFETCH(bool, rejected);
		FakeBackend backend;
		QList<QJsonObject> requests;
		backend.onRequest = [&](const auto& request) { requests.append(request); };
		QStringList order;
		QList<Result<proto::PromptResult>> replies;
		ServerClient client;
		QVERIFY(open(client, backend));
		connect(&client, &ServerClient::frameReceived, this, [&](const proto::ServerFrame& frame) {
			order.append(std::get<proto::ToastFrame>(frame).text);
		});
		const auto prompt = [](ServerClient& to, QString name, QList<Result<proto::PromptResult>>& out,
		                       QStringList& log) -> QCoro::Task<> {
			out.append(co_await to.prompt(u"ses_1"_s, name));
			log.append(name);
		};
		prompt(client, u"first"_s, replies, order);
		prompt(client, u"second"_s, replies, order);
		QTRY_COMPARE(requests.size(), 2);
		const auto id = requests.first().value(u"id"_s);
		for(const auto bad : QJsonArray{false, 0, -1, id.toDouble() + 0.5, 1e30, QString::number(id.toInteger())})
		{
			backend.send({{u"kind"_s, u"response"_s}, {u"id"_s, bad}, {u"ok"_s, false}});
		}
		backend.send({{u"kind"_s, u"future"_s}, {u"id"_s, id}});
		auto event = toastFrame(u"before"_s);
		event.insert(u"id"_s, id);
		backend.send(event);
		fields.insert(u"kind"_s, u"response"_s);
		fields.insert(u"id"_s, requests.last().value(u"id"_s));
		backend.send(fields);
		backend.send(toastFrame(u"between"_s));
		backend.respond(requests.first(), promptResult(u"ok"_s));
		backend.send(toastFrame(u"after"_s));
		QTRY_VERIFY(order.contains(u"after"_s));
		QCOMPARE(order, (QStringList{u"before"_s, u"second"_s, u"between"_s, u"first"_s, u"after"_s}));
		QCOMPARE(replies.size(), 2);
		QVERIFY(!replies.first());
		QCOMPARE(replies.first().error().serverRejected, rejected);
		const auto expectedCode = rejected ? fields.value(u"code"_s).toString() : QString();
		QVERIFY(replies.first().error().code == expectedCode);
		QVERIFY(replies.last() && replies.last()->messageId == u"ok"_s);
		backend.respond(requests.last(), promptResult(u"late"_s));
		backend.send(fields);
		backend.onRequest = [&](const auto& request) { backend.respond(request, promptResult(u"next"_s)); };
		QVERIFY(await(client.prompt(u"ses_1"_s, u"next"_s)).value());
		QCOMPARE(replies.size(), 2);
	}

	void configEnvelopeKeepsProvenance_data()
	{
		QTest::addColumn<QString>("scenario");
		QTest::addColumn<QString>("op");
		for(const auto* op : {"get_config_files", "preview_config_reset", "save_config_file"})
		{
			for(const auto* name : {"clean", "null-fields", "empty-error", "empty-code", "missing-result", "null-result",
			                        "bad-code", "missing", "null", "blank-error", "whitespace", "future", "attachment_missing"})
			{
				QTest::addRow("%s-%s", op, name) << QString::fromLatin1(name) << QString::fromLatin1(op);
			}
		}
		QTest::newRow("detach-null") << u"null-result"_s << u"detach"_s;
		QTest::newRow("prompt-empty") << u"bad-code"_s << u"prompt"_s;
	}

	void configEnvelopeKeepsProvenance()
	{
		QFETCH(QString, scenario);
		QFETCH(QString, op);
		FakeBackend backend;
		// Closing the client can resume both observers, even on a failed assertion.
		int targetDone = 0, otherDone = 0;
		int targetAtEvent = -1, otherAtEvent = -1;
		bool between = false;
		const auto observe = [](auto task, int& count) -> decltype(task) {
			auto result = co_await task;
			++count;
			co_return result;
		};
		ServerClient client;
		QVERIFY(open(client, backend));
		QSignalSpy events(&client, &ServerClient::frameReceived);
		const auto event = connect(&client, &ServerClient::frameReceived, this, [&](const proto::ServerFrame& frame) {
			if(targetAtEvent != -1) return;
			const auto* toast = std::get_if<proto::ToastFrame>(&frame);
			between = toast && toast->text == "between"_L1;
			targetAtEvent = targetDone;
			otherAtEvent = otherDone;
		});
		const auto cleanup = qScopeGuard([&] { disconnect(event); });
		const auto file = u"ref.json"_s;
		const QJsonObject row{{u"file"_s, file}, {u"active"_s, true}, {u"exists"_s, true}, {u"summary"_s, u""_s},
		                      {u"modified_at"_s, 0}, {u"size"_s, 2}};
		QJsonObject body{{u"config_dir"_s, u"/work"_s}, {u"files"_s, QJsonArray{row}}, {u"selected_file"_s, file},
		                 {u"raw_text"_s, u"{}"_s}, {u"parsed"_s, QJsonObject{}}, {u"env_status"_s, QJsonObject{}},
		                 {u"has_jsonc_override"_s, false}, {u"project_overrides"_s, QJsonArray{}}, {u"warnings"_s, QJsonArray{}}};
		if(op == "preview_config_reset"_L1)
		{
			body = {{u"file"_s, file}, {u"revision"_s, u"r"_s}, {u"raw_text"_s, u"{}"_s},
			        {u"release_ids"_s, QJsonArray{}}, {u"changes"_s, QJsonArray{}}};
		}
		const bool success = scenario == "clean"_L1 || scenario == "null-fields"_L1 || op == "detach"_L1;
		const bool positive = success || scenario == "empty-error"_L1 || scenario == "empty-code"_L1
		                      || scenario == "missing-result"_L1 || scenario == "null-result"_L1;
		const bool rejected = !positive && (scenario != "bad-code"_L1 || op == "prompt"_L1);
		QJsonObject frame{{u"kind"_s, u"response"_s}, {u"ok"_s, positive}, {u"future"_s, 1}};
		if(positive)
		{
			frame.insert(u"result"_s, body);
			if(scenario == "empty-error"_L1) frame.insert(u"error"_s, u""_s);
			if(scenario == "empty-code"_L1) frame.insert(u"code"_s, u""_s);
			if(scenario == "missing-result"_L1) frame.remove(u"result"_s);
			if(scenario == "null-result"_L1) frame.insert(u"result"_s, QJsonValue::Null);
			if(scenario == "null-fields"_L1)
			{
				frame.insert(u"error"_s, QJsonValue::Null);
				frame.insert(u"code"_s, QJsonValue::Null);
			}
		}
		else
		{
			frame.insert(u"result"_s, QJsonValue::Null);
			if(scenario == "bad-code"_L1) frame.insert(u"code"_s, u""_s);
			else if(scenario == "null"_L1) frame.insert(u"code"_s, QJsonValue::Null);
			else if(scenario == "blank-error"_L1) frame.insert(u"error"_s, u""_s);
			else if(scenario == "whitespace"_L1) frame.insert(u"code"_s, u"  "_s);
			else if(scenario != "missing"_L1) frame.insert(u"code"_s, scenario);
		}
		auto other = observe(client.prompt(u"ses_1"_s, u"first"_s), otherDone);
		const auto check = [&](auto task) -> void {
			auto observed = observe(std::move(task), targetDone);
			QTRY_VERIFY(backend.requests().size() == 3);
			const auto prompt = backend.requests().at(1);
			const auto target = backend.requests().last();
			QVERIFY(target.value(u"op"_s).toString() == op);
			QVERIFY(prompt.value(u"op"_s).toString() == "prompt"_L1);
			QVERIFY(prompt.contains(u"id"_s) && target.contains(u"id"_s) && prompt.value(u"id"_s) != target.value(u"id"_s));
			QVERIFY(targetDone == 0 && otherDone == 0);
			frame.insert(u"id"_s, target.value(u"id"_s));
			backend.send(frame);
			backend.send(toastFrame(u"between"_s));
			QTRY_VERIFY(targetAtEvent != -1);
			QVERIFY(between && targetAtEvent == 1 && otherAtEvent == 0);
			const auto out = await(std::move(observed));
			QVERIFY(out && out->has_value() == success);
			if(!success)
			{
				const auto& failure = out->error();
				QVERIFY(failure.serverRejected == rejected);
				QVERIFY(failure.code == (rejected ? frame.value(u"code"_s).toString() : QString()));
				QVERIFY(rejected || failure.message == "malformed response"_L1);
			}
			// The duplicate must not be able to supply the result checked above.
			backend.respond(target, body);
			backend.respond(prompt, promptResult(u"first"_s));
		};
		if(op == "get_config_files"_L1) check(client.getConfigFiles());
		else if(op == "save_config_file"_L1) check(client.saveConfigFile(file, u"{}"_s));
		else if(op == "preview_config_reset"_L1) check(client.previewConfigReset(file, u"r"_s, u"{}"_s, {}, {.all = true}));
		else if(op == "detach"_L1) check(client.detach(u"ses_1"_s));
		else check(client.prompt(u"ses_1"_s, u"second"_s));
		if(QTest::currentTestFailed()) return;
		const auto first = await(std::move(other));
		QVERIFY(first && *first && (*first)->messageId == "first"_L1);
		QVERIFY(targetDone == 1 && otherDone == 1);
		QVERIFY(events.size() == 1 && backend.requests().size() == 3 && client.isOpen());
	}

	void errorResponseCarriesTheBackendsText()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) { backend.fail(request, u"Session not found"_s); };
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto attached = await(client.attach(u"ses_nope"_s)).value();

		QVERIFY(!attached.has_value());
		QCOMPARE(attached.error().message, u"Session not found"_s);
	}

	// The snapshot of an Attach must be applied before the events that follow it, which the
	// backend may send in the same breath.
	void responseIsHandledBeforeTheFrameThatFollowsIt()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) {
			backend.respond(request, attachResult());
			backend.send(toastFrame(u"after"_s));
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		QStringList order;
		connect(&client, &ServerClient::frameReceived, this, [&] { order << u"frame"_s; });
		std::optional<Result<proto::SessionSnapshot>> attached;
		[](ServerClient& to, std::optional<Result<proto::SessionSnapshot>>& out, QStringList& log) -> QCoro::Task<> {
			out = co_await to.attach(u"ses_1"_s);
			log << u"response"_s;
		}(client, attached, order);
		QTRY_COMPARE(order, (QStringList{u"response"_s, u"frame"_s}));
		QVERIFY(attached->has_value());
	}

	void framesAreDeliveredInArrivalOrder()
	{
		FakeBackend backend;
		ServerClient client;
		QVERIFY(open(client, backend));
		QStringList texts;
		connect(&client, &ServerClient::frameReceived, this, [&](const proto::ServerFrame& frame) { texts << std::get<proto::ToastFrame>(frame).text; });

		backend.send(toastFrame(u"a"_s));
		backend.send(toastFrame(u"b"_s));
		backend.send(toastFrame(u"c"_s));

		QTRY_COMPARE(texts, (QStringList{u"a"_s, u"b"_s, u"c"_s}));
	}

	void frameDiagnosticsAreFixed_data()
	{
		QTest::addColumn<QString>("scenario");
		for(const auto* name : {"unknown", "object-kind", "missing-field", "bad-json", "array"})
			QTest::newRow(name) << QString::fromLatin1(name);
	}

	void frameDiagnosticsAreFixed()
	{
		QFETCH(QString, scenario);
		FakeBackend backend;
		QStringList order;
		bool valid = true;
		ServerClient client;
		QVERIFY(open(client, backend));
		connect(&client, &ServerClient::frameReceived, this, [&](const proto::ServerFrame& frame) {
			if(const auto* event = std::get_if<proto::ToastFrame>(&frame)) order.append(event->text);
			else valid = false;
		});
		const auto start = [](ServerClient& to, QString name, QStringList& log, bool& ok) -> QCoro::Task<> {
			const auto result = co_await to.prompt(u"s"_s, name);
			ok &= result && result->messageId == name;
			log.append(name);
		};
		start(client, u"one"_s, order, valid);
		start(client, u"two"_s, order, valid);
		QTRY_VERIFY(backend.requests().size() == 3);
		const auto one = backend.requests().at(1);
		const auto two = backend.requests().at(2);
		const auto id = one.value(u"id"_s);
		const bool nonObject = scenario == "bad-json"_L1 || scenario == "array"_L1;
		const bool unknown = scenario == "unknown"_L1;
		FrameDiagnostics observed;
		{
			{
				const std::lock_guard lock(diagnosticMutex);
				diagnostics = {};
				previousHandler = qInstallMessageHandler(captureFrameDiagnostic);
			}
			const auto restore = qScopeGuard([&] {
				const std::lock_guard lock(diagnosticMutex);
				qInstallMessageHandler(previousHandler);
				observed = diagnostics;
			});
			if(nonObject)
			{
				backend.socket()->sendTextMessage(scenario == "array"_L1 ? u"[\"frame-marker\"]"_s : u"frame-marker{"_s);
			}
			else
			{
				QJsonObject frame{{u"id"_s, id}, {u"kind"_s, u"frame-marker"_s}};
				if(scenario == "object-kind"_L1) frame.insert(u"kind"_s, QJsonObject{{u"frame-marker"_s, true}});
				if(scenario == "missing-field"_L1) frame.insert(u"kind"_s, u"toast"_s);
				backend.send(frame);
			}
			backend.send({{u"kind"_s, u"response"_s}, {u"id"_s, 9999}, {u"ok"_s, false}});
			auto before = toastFrame(u"before"_s);
			before.insert(u"id"_s, id);
			backend.send(before);
			backend.respond(two, promptResult(u"two"_s));
			backend.respond(two, promptResult(u"duplicate"_s));
			backend.respond(one, promptResult(u"one"_s));
			backend.send(toastFrame(u"after"_s));
			QTRY_VERIFY(order.contains(u"after"_s));
		}
		QVERIFY(valid && client.isOpen() && backend.requests().size() == 3);
		QVERIFY(order == (QStringList{u"before"_s, u"two"_s, u"one"_s, u"after"_s}));
		QVERIFY(!observed.unexpected);
		QVERIFY(observed.nonObject == int(nonObject) && observed.unknown == int(unknown));
		QVERIFY(observed.malformed == int(!nonObject && !unknown));
	}

	void frameKindsFromTheFutureAreSkipped()
	{
		FakeBackend backend;
		ServerClient client;
		QVERIFY(open(client, backend));
		QSignalSpy frames(&client, &ServerClient::frameReceived);

		backend.send({{u"kind"_s, u"from_the_future"_s}});
		backend.send(toastFrame(u"still works"_s));

		QTRY_COMPARE(frames.size(), 1);
	}

	void closingTheConnectionFailsPendingRequests()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject&) { backend.socket()->close(); };
		ServerClient client;
		QVERIFY(open(client, backend));
		QSignalSpy closed(&client, &ServerClient::closed);

		const auto result = await(client.prompt(u"ses_1"_s, u"hi"_s)).value();

		QVERIFY(!result.has_value());
		QCOMPARE(result.error().message, u"connection closed"_s);
		QTRY_COMPARE(closed.size(), 1);
		QVERIFY(!client.isOpen());
	}

	void silentBackendGetsOnePingAndIsDropped()
	{
		FakeBackend backend;
		backend.onRequest = [](const QJsonObject&) {}; // never answers
		ServerClient client;
		client.setHeartbeat({.pingAfter = 100ms, .deadAfter = 500ms, .tick = 20ms});
		QVERIFY(open(client, backend));
		QSignalSpy closed(&client, &ServerClient::closed);

		QTRY_COMPARE_WITH_TIMEOUT(closed.size(), 1, DropTimeout);

		QCOMPARE(closed.first().first().toString(), u"the backend stopped answering"_s);
		QVERIFY(!client.isOpen());
		const auto pings = std::count_if(backend.requests().begin(), backend.requests().end(),
		                                 [](const QJsonObject& request) { return request.value(u"op"_s).toString() == u"ping"_s; });
		QCOMPARE(pings, 1); // not another one while the first is unanswered
	}

	void answeredPingsKeepTheConnection()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) { backend.respond(request, {}); };
		ServerClient client;
		client.setHeartbeat({.pingAfter = 50ms, .deadAfter = 500ms, .tick = 10ms});
		QVERIFY(open(client, backend));
		QSignalSpy closed(&client, &ServerClient::closed);

		QTest::qWait(WatchPeriod);

		QVERIFY(client.isOpen());
		QCOMPARE(closed.size(), 0);
		QVERIFY(backend.requests().size() >= 3); // Hello and at least two pings
	}

	void requestsWithoutAConnectionFail()
	{
		ServerClient client;
		const auto result = await(client.prompt(u"ses_1"_s, u"hi"_s)).value();
		QVERIFY(!result.has_value());
		QCOMPARE(result.error().message, u"not connected"_s);
	}

	void closeFailsPendingRequestsAtOnce()
	{
		FakeBackend backend;
		backend.onRequest = [](const QJsonObject&) {}; // never answers
		ServerClient client;
		QVERIFY(open(client, backend));

		std::optional<Result<proto::PromptResult>> result;
		[](ServerClient& to, std::optional<Result<proto::PromptResult>>& out) -> QCoro::Task<> {
			out = co_await to.prompt(u"ses_1"_s, u"hi"_s);
		}(client, result);
		QVERIFY(!result);

		client.close();

		QVERIFY(result); // resumed before close() returned
		QVERIFY(!result->has_value());
	}

	void completeShellSendsRequestAndParsesItems()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) {
			QCOMPARE(request.value(u"op"_s).toString(), u"complete_shell"_s);
			QCOMPARE(request.value(u"cwd"_s).toString(), u"/work"_s);
			QCOMPARE(request.value(u"line"_s).toString(), u"git ch"_s);
			QCOMPARE(request.value(u"cursor"_s).toInt(), 6);
			QCOMPARE(request.value(u"limit"_s).toInt(), 50);
			backend.respond(request,
			                {{u"items"_s,
			                  QJsonArray{QJsonObject{{u"value"_s, u"checkout"_s}, {u"description"_s, u"Switch branches"_s}},
			                             QJsonObject{{u"value"_s, u"cherry-pick"_s}}}}});
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto result = await(client.completeShell(u"/work"_s, u"git ch"_s, 6, 50)).value();

		QVERIFY(result);
		QCOMPARE(result->size(), 2);
		QCOMPARE(result->at(0).value, u"checkout"_s);
		QCOMPARE(result->at(0).description, u"Switch branches"_s);
		QCOMPARE(result->at(1).value, u"cherry-pick"_s);
		QCOMPARE(result->at(1).description, QString());
	}

	void setTitleSendsRequestAndParsesSession()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) {
			QCOMPARE(request.value(u"op"_s).toString(), u"set_title"_s);
			QCOMPARE(request.value(u"session_id"_s).toString(), u"ses_1"_s);
			QCOMPARE(request.value(u"title"_s).toString(), u"Fix parser"_s);
			backend.respond(request, {{u"session"_s, sessionInfoJson(u"ses_1"_s, {.title = u"Fix parser"_s})}});
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto result = await(client.setTitle(u"ses_1"_s, u"Fix parser"_s)).value();

		QVERIFY(result);
		QCOMPARE(result->id, u"ses_1"_s);
		QCOMPARE(result->title, u"Fix parser"_s);
	}

	void listHistoryPageSendsOffsetExcludeLiveAndParsesTotal()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) {
			QCOMPARE(request.value(u"op"_s).toString(), u"list_history"_s);
			QCOMPARE(request.value(u"cwd"_s).toString(), u"/work"_s);
			QCOMPARE(request.value(u"limit"_s).toInt(), 50);
			QCOMPARE(request.value(u"offset"_s).toInt(), 100);
			QCOMPARE(request.value(u"exclude_live"_s).toBool(), true);
			QCOMPARE(request.value(u"creator"_s).toString(), u"user"_s);
			QCOMPARE(request.value(u"query"_s).toString(), u"fix"_s);
			backend.respond(request, {{u"sessions"_s, QJsonArray{sessionInfoJson(u"ses_h"_s, {.title = u"Paged"_s, .live = false})}}, {u"total"_s, 142}});
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto result = await(client.listHistoryPage(u"/work"_s, 50, 100, u"user"_s, u"fix"_s, true)).value();
		QVERIFY(result);
		QCOMPARE(result->total, 142);
		QCOMPARE(result->sessions.size(), 1);
		QCOMPARE(result->sessions.first().id, u"ses_h"_s);
	}

	void runToolNowSendsRequestAndParsesResult()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) {
			QCOMPARE(request.value(u"op"_s).toString(), u"run_tool_now"_s);
			QCOMPARE(request.value(u"session_id"_s).toString(), u"ses_1"_s);
			const bool hasCallId = request.contains(u"call_id"_s);
			if(hasCallId)
			{
				QCOMPARE(request.value(u"call_id"_s).toString(), u"call_9"_s);
			}
			backend.respond(request, {{u"ran"_s, hasCallId}});
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto withCallId = await(client.runToolNow(u"ses_1"_s, u"call_9"_s)).value();
		QVERIFY(withCallId);
		QVERIFY(withCallId->ran);

		const auto withoutCallId = await(client.runToolNow(u"ses_1"_s)).value();
		QVERIFY(withoutCallId);
		QVERIFY(!withoutCallId->ran);
	}

	void resolveSessionsSendsQueriesAndParsesResult()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) {
			QCOMPARE(request.value(u"op"_s).toString(), u"resolve_sessions"_s);
			QCOMPARE(request.value(u"queries"_s).toArray(), (QJsonArray{u"ses_a1b2c3d4"_s, u"worker"_s, u"ses_missing"_s}));
			backend.respond(request, {{u"resolved"_s, QJsonObject{{u"ses_a1b2c3d4"_s, u"ses_a1b2c3d4"_s},
			                                                      {u"ses_missing"_s, QJsonValue::Null},
			                                                      {u"worker"_s, u"ses_a1b2c3d4"_s}}}});
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto result = await(client.resolveSessions({u"ses_a1b2c3d4"_s, u"worker"_s, u"ses_missing"_s})).value();
		QVERIFY(result);
		QCOMPARE(result->resolved.size(), 3);
		QCOMPARE(result->resolved.value(u"ses_a1b2c3d4"_s), std::optional<QString>(u"ses_a1b2c3d4"_s));
		QVERIFY(result->resolved.contains(u"ses_missing"_s));
		QVERIFY(!result->resolved.value(u"ses_missing"_s).has_value());
		QCOMPARE(result->resolved.value(u"worker"_s), std::optional<QString>(u"ses_a1b2c3d4"_s));
	}

	void listReleasesSummaryAndGetReleaseNotesRoundtrip()
	{
		FakeBackend backend;
		backend.onRequest = [&](const QJsonObject& request) {
			const QString op = request.value(u"op"_s).toString();
			if(op == u"list_releases"_s)
			{
				QVERIFY(!request.contains(u"page"_s));
				QVERIFY(!request.contains(u"per_page"_s));
				QCOMPARE(request.value(u"include_prerelease"_s).toBool(), true);
				QCOMPARE(request.value(u"summary_only"_s).toBool(), true);
				backend.respond(request,
				                {{u"releases"_s, QJsonArray{QJsonObject{{u"tag"_s, u"v0.2.7-rc.8"_s},
				                                                        {u"name"_s, u"v0.2.7-rc.8"_s},
				                                                        {u"published_at"_s, u"2026-12-10T10:00:00Z"_s},
				                                                        {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.2.7-rc.8"_s},
				                                                        {u"prerelease"_s, true},
				                                                        {u"is_current"_s, false},
				                                                        {u"has_matching_asset"_s, true}}}},
				                 {u"page"_s, 1},
				                 {u"has_more"_s, false},
				                 {u"include_prerelease"_s, true}});
				return;
			}
			QCOMPARE(op, u"get_release_notes"_s);
			QCOMPARE(request.value(u"tag"_s).toString(), u"v0.2.7-rc.8"_s);
			backend.respond(request,
			                {{u"tag"_s, u"v0.2.7-rc.8"_s},
			                 {u"name"_s, u"ref v0.2.7-rc.8"_s},
			                 {u"body"_s, u"## Notes\n\n- On demand"_s},
			                 {u"published_at"_s, u"2026-12-10T10:00:00Z"_s},
			                 {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.2.7-rc.8"_s},
			                 {u"prerelease"_s, true},
			                 {u"is_current"_s, false},
			                 {u"has_matching_asset"_s, true}});
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto catalog = await(client.listReleases(std::nullopt, std::nullopt, true, true)).value();
		QVERIFY(catalog);
		QCOMPARE(catalog->releases.size(), 1);
		QCOMPARE(catalog->releases.first().tag, u"v0.2.7-rc.8"_s);
		QVERIFY(catalog->releases.first().body.isEmpty());

		const auto notes = await(client.getReleaseNotes(u"v0.2.7-rc.8"_s)).value();
		QVERIFY(notes);
		QCOMPARE(notes->tag, u"v0.2.7-rc.8"_s);
		QCOMPARE(notes->name, u"ref v0.2.7-rc.8"_s);
		QCOMPARE(notes->body, u"## Notes\n\n- On demand"_s);
	}

	void checkUpdateWithAndWithoutCatalogRoundtrip()
	{
		FakeBackend backend;
		int callIndex = 0;
		const QJsonObject statusObj{{u"current_version"_s, u"0.2.7"_s},
		                            {u"is_release_build"_s, true},
		                            {u"has_update"_s, true},
		                            {u"latest_version"_s, u"0.2.8"_s},
		                            {u"latest_tag"_s, u"v0.2.8"_s},
		                            {u"can_apply_update"_s, true},
		                            {u"phase"_s, u"idle"_s},
		                            {u"downloaded_bytes"_s, 0}};
		backend.onRequest = [&](const QJsonObject& request) {
			QCOMPARE(request.value(u"op"_s).toString(), u"check_update"_s);
			++callIndex;
			if(callIndex == 1)
			{
				backend.respond(request,
				                {{u"status"_s, statusObj},
				                 {u"catalog"_s,
				                  QJsonObject{{u"releases"_s, QJsonArray{QJsonObject{{u"tag"_s, u"v0.2.8"_s},
				                                                                     {u"name"_s, u"v0.2.8"_s},
				                                                                     {u"published_at"_s, u"2026-12-12T10:00:00Z"_s},
				                                                                     {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.2.8"_s},
				                                                                     {u"prerelease"_s, false},
				                                                                     {u"is_current"_s, false},
				                                                                     {u"has_matching_asset"_s, true}}}},
				                              {u"page"_s, 1},
				                              {u"has_more"_s, false},
				                              {u"include_prerelease"_s, true}}}});
				return;
			}
			backend.respond(request, {{u"status"_s, statusObj}});
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto withCatalog = await(client.checkUpdate(true, std::nullopt)).value();
		QVERIFY(withCatalog);
		QCOMPARE(withCatalog->status.latestVersion, std::optional<QString>(u"0.2.8"_s));
		QVERIFY(withCatalog->catalog.has_value());
		QCOMPARE(withCatalog->catalog->releases.size(), 1);
		QCOMPARE(withCatalog->catalog->releases.first().tag, u"v0.2.8"_s);
		QVERIFY(withCatalog->catalog->includePrerelease);

		const auto withoutCatalog = await(client.checkUpdate(false, false)).value();
		QVERIFY(withoutCatalog);
		QCOMPARE(withoutCatalog->status.currentVersion, u"0.2.7"_s);
		QVERIFY(!withoutCatalog->catalog.has_value());
	}

	void getGoalFileRoundtripsTextImageAndError()
	{
		FakeBackend backend;
		int callIndex = 0;
		backend.onRequest = [&](const QJsonObject& request) {
			QCOMPARE(request.value(u"op"_s).toString(), u"get_goal_file"_s);
			QCOMPARE(request.value(u"session_id"_s).toString(), u"ses_1"_s);
			QCOMPARE(request.value(u"message_id"_s).toString(), u"msg_1"_s);
			QCOMPARE(request.value(u"call_id"_s).toString(), u"call_goal"_s);
			++callIndex;
			if(callIndex == 1)
			{
				QCOMPARE(request.value(u"path"_s).toString(), u"/work/plan.md"_s);
				backend.respond(request,
				                {{u"file"_s,
				                  QJsonObject{{u"type"_s, u"text"_s},
				                              {u"path"_s, u"/work/plan.md"_s},
				                              {u"bytes"_s, 11},
				                              {u"text"_s, u"# Hello\nOk\n"_s}}}});
				return;
			}
			if(callIndex == 2)
			{
				QCOMPARE(request.value(u"path"_s).toString(), u"/work/pic.png"_s);
				backend.respond(request,
				                {{u"file"_s,
				                  QJsonObject{{u"type"_s, u"image"_s},
				                              {u"path"_s, u"/work/pic.png"_s},
				                              {u"bytes"_s, 70},
				                              {u"image"_s,
				                               QJsonObject{{u"mime"_s, u"image/png"_s},
				                                           {u"data"_s, u"AAAA"_s},
				                                           {u"size"_s, 70}}}}}});
				return;
			}
			backend.fail(request, u"Path is not a goal file of this tool call: /work/other.md"_s);
		};
		ServerClient client;
		QVERIFY(open(client, backend));

		const auto textResult = await(client.getGoalFile(u"ses_1"_s, u"msg_1"_s, u"call_goal"_s, u"/work/plan.md"_s)).value();
		QVERIFY(textResult);
		QVERIFY(std::holds_alternative<proto::GoalFileText>(*textResult));
		const auto& textFile = std::get<proto::GoalFileText>(*textResult);
		QCOMPARE(textFile.bytes, quint64(11));
		QCOMPARE(textFile.text, u"# Hello\nOk\n"_s);

		const auto imageResult = await(client.getGoalFile(u"ses_1"_s, u"msg_1"_s, u"call_goal"_s, u"/work/pic.png"_s)).value();
		QVERIFY(imageResult);
		QVERIFY(std::holds_alternative<proto::GoalFileImage>(*imageResult));
		const auto& imageFile = std::get<proto::GoalFileImage>(*imageResult);
		QCOMPARE(imageFile.image.mime, u"image/png"_s);
		QCOMPARE(imageFile.image.data, u"AAAA"_s);
		QCOMPARE(imageFile.image.size, std::optional<quint64>(quint64(70)));

		const auto failed = await(client.getGoalFile(u"ses_1"_s, u"msg_1"_s, u"call_goal"_s, u"/work/other.md"_s)).value();
		QVERIFY(!failed);
		QCOMPARE(failed.error().message, u"Path is not a goal file of this tool call: /work/other.md"_s);
	}
};
QTEST_GUILESS_MAIN(TestServerClient)
#include "tst_server_client.moc"
