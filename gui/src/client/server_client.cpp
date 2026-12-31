#include "client/server_client.h"

#include "proto/parse.h"
#include "proto/request.h"

#include <QJsonDocument>
#include <QLoggingCategory>
#include <QUrlQuery>

#include <utility>
#include <type_traits>


using namespace Qt::StringLiterals;

namespace refgui::client
{
namespace
{

Q_LOGGING_CATEGORY(lcClient, "refgui.client")

const QString ClientName = u"ref-gui"_s;
const QString BackendSilent = u"the backend stopped answering"_s;

// The token goes in the URL as well as in Hello, the way ref-server's other clients send it.
QUrl withToken(QUrl url, const QString& token)
{
	if(token.isEmpty())
	{
		return url;
	}
	QUrlQuery query(url);
	query.addQueryItem(u"token"_s, token);
	url.setQuery(query);
	return url;
}

std::optional<quint64> responseId(const QJsonObject& object)
{
	const auto id = object.value(u"id"_s);
	if(object.value(u"kind"_s).toString() != "response"_L1 || !id.isDouble() || id.toInteger(-1) <= 0)
	{
		return std::nullopt;
	}
	return static_cast<quint64>(id.toInteger());
}

bool validConfigEnvelope(const QJsonObject& object)
{
	const auto absent = [](const QJsonValue& value) { return value.isUndefined() || value.isNull(); };
	const auto ok = object.value(u"ok"_s);
	const auto result = object.value(u"result"_s);
	const auto error = object.value(u"error"_s);
	const auto code = object.value(u"code"_s);
	if(!ok.isBool())
	{
		return false;
	}
	if(ok.toBool())
	{
		return result.isObject() && absent(error) && absent(code);
	}
	return absent(result) && (absent(error) || error.isString())
	       && (absent(code) || (code.isString() && !code.toString().isEmpty()));
}

template<typename Parse>
auto asResult(const Result<QJsonObject>& response, Parse&& parse)
	-> Result<typename std::invoke_result_t<Parse, const QJsonObject&>::value_type>
{
	if(!response)
	{
		return std::unexpected(response.error());
	}
	auto parsed = std::forward<Parse>(parse)(*response);
	if(!parsed)
	{
		return std::unexpected(Failure(u"unexpected response: %1"_s.arg(parsed.error().message)));
	}
	return std::move(*parsed);
}

Result<void> asVoidResult(const Result<QJsonObject>& response)
{
	if(!response)
	{
		return std::unexpected(response.error());
	}
	return {};
}

} // namespace

ServerClient::ServerClient(QObject* parent)
	: QObject(parent)
{
	// Frames are bounded by the protocol, not by Qt: a snapshot can be large.
	m_socket.setMaxAllowedIncomingFrameSize(QWebSocket::maxIncomingFrameSize());
	m_socket.setMaxAllowedIncomingMessageSize(QWebSocket::maxIncomingMessageSize());

	connect(&m_socket, &QWebSocket::textMessageReceived, this, &ServerClient::onTextMessage);
	connect(&m_socket, &QWebSocket::disconnected, this, &ServerClient::onDisconnected);
	connect(&m_heartbeatTimer, &QTimer::timeout, this, &ServerClient::onHeartbeat);

	m_connectTimer.setSingleShot(true);
	connect(&m_connectTimer, &QTimer::timeout, this, [this] { finishConnecting(false); });
	connect(&m_socket, &QWebSocket::connected, this, [this] { finishConnecting(true); });
	connect(&m_socket, &QWebSocket::errorOccurred, this, [this] { finishConnecting(false); });
}

ServerClient::~ServerClient()
{
	failPending(ConnectionClosed);
}

bool ServerClient::ConnectAwaiter::await_ready()
{
	client.m_connectOutcome = false;
	client.m_socket.open(url);
	// A URL the socket refuses ends here, before anything could be awaited.
	return client.m_socket.state() == QAbstractSocket::UnconnectedState;
}

void ServerClient::ConnectAwaiter::await_suspend(std::coroutine_handle<> handle)
{
	client.m_connectWaiter = handle;
	if(timeout.count() > 0)
	{
		client.m_connectTimer.start(timeout);
	}
}

void ServerClient::finishConnecting(bool connected)
{
	const std::coroutine_handle<> waiter = std::exchange(m_connectWaiter, {});
	if(!waiter)
	{
		return;
	}
	m_connectTimer.stop();
	m_connectOutcome = connected;
	waiter.resume();
}

QCoro::Task<Result<proto::HelloResult>> ServerClient::open(Endpoint endpoint,
                                                           QString cwd,
                                                           std::chrono::milliseconds timeout,
                                                           QList<proto::NotifyFrame::Kind> notify,
                                                           std::optional<qint64> clientPid,
                                                           QStringList relaunchArgs,
                                                           QString clientCwd)
{
	if(m_socket.state() != QAbstractSocket::UnconnectedState)
	{
		m_socket.abort();
	}
	m_closeReason.clear();
	const bool connected = co_await ConnectAwaiter{*this, withToken(endpoint.url, endpoint.token), timeout};
	if(!connected)
	{
		const QString reason = m_socket.errorString();
		m_socket.abort();
		co_return std::unexpected(reason);
	}

	// Also a backend that never answers Hello is given up on.
	m_silence.start();
	m_heartbeatTimer.start(m_heartbeat.tick);
	const Result<QJsonObject> response = co_await request(proto::request::hello(ClientName, cwd, endpoint.token, notify, clientPid, relaunchArgs, clientCwd));
	const Result<proto::HelloResult> hello = asResult(response, proto::parseHelloResult);
	if(!hello)
	{
		close();
		co_return hello;
	}
	m_helloDone = true;
	co_return hello;
}

void ServerClient::setHeartbeat(const Heartbeat& heartbeat)
{
	m_heartbeat = heartbeat;
	if(m_heartbeatTimer.isActive())
	{
		m_heartbeatTimer.start(m_heartbeat.tick);
	}
}

void ServerClient::onHeartbeat()
{
	const auto silence = std::chrono::milliseconds(m_silence.elapsed());
	if(silence >= m_heartbeat.deadAfter)
	{
		qCWarning(lcClient) << "no word from the backend for" << silence.count() << "ms; dropping the connection";
		m_closeReason = BackendSilent;
		m_socket.abort();
		return;
	}
	// Before Hello is answered the backend does not take requests.
	if(silence >= m_heartbeat.pingAfter && m_helloDone && !m_pingOutstanding)
	{
		ping();
	}
}

QCoro::Task<> ServerClient::ping()
{
	m_pingOutstanding = true;
	const Result<QJsonObject> answer = co_await request(proto::request::ping());
	m_pingOutstanding = false;
	// Nothing else to do on failure: the connection is gone already, or the dead-peer check in
	// onHeartbeat() drops it when the backend stays silent.
	if(!answer)
	{
		qCDebug(lcClient) << "ping failed:" << answer.error();
	}
}

void ServerClient::stopHeartbeat()
{
	m_heartbeatTimer.stop();
	m_helloDone = false;
	m_pingOutstanding = false;
}

void ServerClient::close()
{
	stopHeartbeat();
	m_closeReason = ConnectionClosed;
	// After a failed handshake Qt 6.12 would write a Close frame to a closed TCP socket.
	if(isOpen())
	{
		m_socket.close();
	}
	if(m_socket.state() != QAbstractSocket::UnconnectedState)
	{
		m_socket.abort();
	}
	failPending(ConnectionClosed);
	finishConnecting(false);
}

bool ServerClient::isOpen() const
{
	return m_socket.state() == QAbstractSocket::ConnectedState;
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::createSession(QString cwd,
                                                                   std::optional<QString> agent,
                                                                   std::optional<proto::ModelRef> model,
                                                                   std::optional<proto::SessionGoal> goal)
{
	co_return asResult(co_await request(proto::request::createSession(cwd, agent, model, goal)), proto::parseSessionResult);
}

QCoro::Task<Result<proto::SessionSnapshot>> ServerClient::attach(QString sessionId,
                                                                bool foreground,
                                                                std::optional<int> limit,
                                                                std::optional<proto::GoalUpdate> goal)
{
	co_return asResult(co_await request(proto::request::attach(sessionId, foreground, limit, goal)), proto::parseAttachResult);
}

QCoro::Task<Result<void>> ServerClient::detach(QString sessionId)
{
	co_return asVoidResult(co_await request(proto::request::detach(sessionId)));
}

QCoro::Task<Result<proto::ServerConfig>> ServerClient::getConfig(std::optional<QString> cwd)
{
	co_return asResult(co_await request(proto::request::getConfig(cwd)), proto::parseConfigResult);
}

QCoro::Task<Result<proto::ReloadConfigResult>> ServerClient::reloadConfig(std::optional<QString> cwd)
{
	co_return asResult(co_await request(proto::request::reloadConfig(cwd)), proto::parseReloadConfigResult);
}

QCoro::Task<Result<proto::ConfigFilesInfo>> ServerClient::getConfigFiles(std::optional<QString> file, std::optional<QString> cwd)
{
	const auto response = co_await request(proto::request::getConfigFiles(file, cwd));
	if(response)
	{
		// Fields::value would conflate an omitted parsed field with explicit null.
		const auto parsed = response->value(u"parsed"_s);
		const auto error = response->value(u"parse_error"_s);
		const bool valid = parsed.isObject() && (error.isUndefined() || error.isNull());
		const bool broken = parsed.isNull() && error.isString();
		if(!valid && !broken)
		{
			co_return std::unexpected(Failure(u"invalid configuration snapshot"_s));
		}
	}
	co_return asResult(response, proto::parseConfigFilesResult);
}

QCoro::Task<Result<proto::ConfigResetPreview>> ServerClient::previewConfigReset(
	    QString file, QString expectedRevision, QString content, QStringList releaseIds, proto::ResetTarget target)
{
	co_return asResult(co_await request(proto::request::previewConfigReset(file, expectedRevision, content, releaseIds, target)),
	                   proto::parseConfigResetPreviewResult);
}

QCoro::Task<Result<proto::ConfigFilesInfo>> ServerClient::saveConfigFile(QString file, QString content, std::optional<QString> cwd,
    std::optional<QString> expectedRevision, QStringList releaseIds)
{
	co_return asResult(co_await request(proto::request::saveConfigFile(file, content, cwd, expectedRevision, releaseIds)), proto::parseConfigFilesResult);
}

QCoro::Task<Result<proto::ConfigFilesInfo>> ServerClient::createConfigFile(std::optional<QString> label,
                                                                           bool cloneCurrent,
                                                                           std::optional<QString> content,
                                                                           std::optional<QString> cwd,
                                                                           std::optional<QString> file,
                                                                           std::optional<proto::ConfigSubscriptionInput> subscription)
{
	co_return asResult(co_await request(proto::request::createConfigFile(label, cloneCurrent, content, cwd, file, subscription)), proto::parseConfigFilesResult);
}

QCoro::Task<Result<proto::ConfigFilesInfo>> ServerClient::selectConfigFile(QString file, std::optional<QString> cwd)
{
	co_return asResult(co_await request(proto::request::selectConfigFile(file, cwd)), proto::parseConfigFilesResult);
}

QCoro::Task<Result<proto::ConfigFilesInfo>> ServerClient::deleteConfigFile(QString file, std::optional<QString> cwd,
    std::optional<QString> expectedRevision)
{
	co_return asResult(co_await request(proto::request::deleteConfigFile(file, cwd, expectedRevision)), proto::parseConfigFilesResult);
}

QCoro::Task<Result<proto::ConfigFilesInfo>> ServerClient::setConfigSubscription(QString file,
                                                                                std::optional<proto::ConfigSubscriptionInput> subscription,
                                                                                std::optional<QString> cwd,
    std::optional<QString> expectedRevision)
{
	co_return asResult(co_await request(proto::request::setConfigSubscription(file, subscription, cwd, expectedRevision)), proto::parseConfigFilesResult);
}

QCoro::Task<Result<proto::ConfigFilesInfo>> ServerClient::refreshConfigSubscription(QString file, std::optional<QString> cwd)
{
	co_return asResult(co_await request(proto::request::refreshConfigSubscription(file, cwd)), proto::parseConfigFilesResult);
}

QCoro::Task<Result<QList<proto::SessionInfo>>> ServerClient::listSessions()
{
	co_return asResult(co_await request(proto::request::listSessions()), proto::parseSessionsResult);
}

QCoro::Task<Result<QList<proto::SessionInfo>>> ServerClient::watchAll(bool enabled)
{
	co_return asResult(co_await request(proto::request::watchAll(enabled)), proto::parseSessionsResult);
}

QCoro::Task<Result<QList<proto::SessionInfo>>> ServerClient::listHistory(QString cwd, int limit, QString creator, QString query)
{
	co_return asResult(co_await request(proto::request::listHistory(cwd, limit, creator, query)), proto::parseSessionsResult);
}

QCoro::Task<Result<proto::HistoryPage>> ServerClient::listHistoryPage(QString cwd, int limit, int offset, QString creator, QString query, bool excludeLive)
{
	co_return asResult(co_await request(proto::request::listHistory(cwd, limit, creator, query, offset, excludeLive)), proto::parseHistoryResult);
}

QCoro::Task<Result<proto::ResolveSessionsResult>> ServerClient::resolveSessions(QStringList queries)
{
	co_return asResult(co_await request(proto::request::resolveSessions(queries)), proto::parseResolveSessionsResult);
}

QCoro::Task<Result<proto::PromptResult>> ServerClient::prompt(QString sessionId, QString text, QList<proto::ImageData> images)
{
	co_return asResult(co_await request(proto::request::prompt(sessionId, text, images)), proto::parsePromptResult);
}

QCoro::Task<Result<proto::RemovedPrompt>> ServerClient::undo(QString sessionId, std::optional<QString> messageId)
{
	co_return asResult(co_await request(proto::request::undo(sessionId, messageId)), proto::parseUndoResult);
}

QCoro::Task<Result<proto::RemovedPrompt>> ServerClient::removeQueued(QString sessionId, QString messageId)
{
	co_return asResult(co_await request(proto::request::removeQueued(sessionId, messageId)), proto::parseRemovedPromptResult);
}

QCoro::Task<Result<void>> ServerClient::shell(QString sessionId, QString command)
{
	co_return asVoidResult(co_await request(proto::request::shell(sessionId, command)));
}

QCoro::Task<Result<QStringList>> ServerClient::listFiles(QString cwd, QString query, int limit)
{
	co_return asResult(co_await request(proto::request::listFiles(cwd, query, limit)), proto::parseFilesResult);
}

QCoro::Task<Result<QString>> ServerClient::expandCommand(QString name, QString args, QString cwd)
{
	co_return asResult(co_await request(proto::request::expandCommand(name, args, cwd)), proto::parseTextResult);
}

QCoro::Task<Result<void>> ServerClient::setNotify(QList<proto::NotifyFrame::Kind> kinds)
{
	co_return asVoidResult(co_await request(proto::request::setNotify(kinds)));
}

QCoro::Task<Result<void>> ServerClient::setFocus(bool focused, QStringList sessions)
{
	co_return asVoidResult(co_await request(proto::request::setFocus(focused, sessions)));
}

QCoro::Task<Result<void>> ServerClient::abort(QString sessionId)
{
	co_return asVoidResult(co_await request(proto::request::abort(sessionId)));
}

QCoro::Task<Result<void>> ServerClient::permissionReply(QString sessionId, QString callId, bool allow, bool always)
{
	co_return asVoidResult(co_await request(proto::request::permissionReply(sessionId, callId, allow, always)));
}

QCoro::Task<Result<void>> ServerClient::questionReply(QString sessionId, QString callId, std::optional<QList<QStringList>> answers)
{
	co_return asVoidResult(co_await request(proto::request::questionReply(sessionId, callId, answers)));
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::setModel(QString sessionId, proto::ModelRef model)
{
	co_return asResult(co_await request(proto::request::setModel(sessionId, model)), proto::parseSessionResult);
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::setAgent(QString sessionId, QString agent)
{
	co_return asResult(co_await request(proto::request::setAgent(sessionId, agent)), proto::parseSessionResult);
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::setVariant(QString sessionId, std::optional<QString> variant)
{
	co_return asResult(co_await request(proto::request::setVariant(sessionId, variant)), proto::parseSessionResult);
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::rename(QString sessionId, QString name)
{
	co_return asResult(co_await request(proto::request::rename(sessionId, name)), proto::parseSessionResult);
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::setTitle(QString sessionId, QString title)
{
	co_return asResult(co_await request(proto::request::setTitle(sessionId, title)), proto::parseSessionResult);
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::setPinned(QString sessionId, bool pinned)
{
	co_return asResult(co_await request(proto::request::setPinned(sessionId, pinned)), proto::parseSessionResult);
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::setGoal(QString sessionId, std::optional<proto::SessionGoal> goal)
{
	co_return asResult(co_await request(proto::request::setGoal(sessionId, goal)), proto::parseSessionResult);
}

QCoro::Task<Result<proto::SessionInfo>> ServerClient::setCwd(QString sessionId, QString path)
{
	co_return asResult(co_await request(proto::request::setCwd(sessionId, path)), proto::parseSessionResult);
}

QCoro::Task<Result<void>> ServerClient::compact(QString sessionId)
{
	co_return asVoidResult(co_await request(proto::request::compact(sessionId)));
}

QCoro::Task<Result<void>> ServerClient::closeSession(QString sessionId)
{
	co_return asVoidResult(co_await request(proto::request::close(sessionId)));
}

QCoro::Task<Result<void>> ServerClient::deleteSession(QString sessionId)
{
	co_return asVoidResult(co_await request(proto::request::deleteSession(sessionId)));
}

QCoro::Task<Result<QString>> ServerClient::exportTranscript(QString sessionId, QString path)
{
	co_return asResult(co_await request(proto::request::exportTranscript(sessionId, path)), proto::parsePathResult);
}

QCoro::Task<Result<QString>> ServerClient::peerCommand(QString sessionId, QString command, QString args)
{
	co_return asResult(co_await request(proto::request::peerCommand(sessionId, command, args)), proto::parseTextResult);
}

QCoro::Task<Result<QList<proto::McpServerStatus>>> ServerClient::mcpStatus(std::optional<QString> cwd)
{
	co_return asResult(co_await request(proto::request::mcpStatus(cwd)), proto::parseMcpResult);
}

QCoro::Task<Result<proto::DirListing>> ServerClient::listDirs(QString path, std::optional<QString> cwd, bool includeFiles)
{
	co_return asResult(co_await request(proto::request::listDirs(path, cwd, includeFiles)), proto::parseDirsResult);
}

QCoro::Task<Result<QStringList>> ServerClient::listBinaries(QString query, std::optional<int> limit)
{
	co_return asResult(co_await request(proto::request::listBinaries(query, limit)), proto::parseBinariesResult);
}

QCoro::Task<Result<QList<proto::ShellCompletionItem>>> ServerClient::completeShell(QString cwd,
                                                                                   QString line,
                                                                                   std::optional<int> cursor,
                                                                                   std::optional<int> limit)
{
	co_return asResult(co_await request(proto::request::completeShell(cwd, line, cursor, limit)),
	                   proto::parseShellCompletionResult);
}

QCoro::Task<Result<proto::MessagesPage>> ServerClient::messages(QString sessionId, QString before, int limit)
{
	co_return asResult(co_await request(proto::request::messages(sessionId, before, limit)), proto::parseMessagesResult);
}

QCoro::Task<Result<proto::MessagesPage>> ServerClient::messagesRange(QString sessionId,
                                                                    quint64 startSeq,
                                                                    quint64 endSeq,
                                                                    std::optional<int> limit)
{
	co_return asResult(co_await request(proto::request::messagesRange(sessionId, startSeq, endSeq, limit)), proto::parseMessagesResult);
}

QCoro::Task<Result<proto::ImageData>> ServerClient::getImage(QString sessionId, QString imageId)
{
	co_return asResult(co_await request(proto::request::getImage(sessionId, imageId)), proto::parseImageResult);
}

QCoro::Task<Result<proto::GoalFileContent>> ServerClient::getGoalFile(QString sessionId, QString messageId, QString callId, QString path)
{
	co_return asResult(co_await request(proto::request::getGoalFile(sessionId, messageId, callId, path)), proto::parseGoalFileResult);
}

QCoro::Task<Result<proto::RetryNowResult>> ServerClient::retryNow(QString sessionId)
{
	co_return asResult(co_await request(proto::request::retryNow(sessionId)), proto::parseRetryNowResult);
}

QCoro::Task<Result<proto::RunToolNowResult>> ServerClient::runToolNow(QString sessionId, QString callId)
{
	co_return asResult(co_await request(proto::request::runToolNow(sessionId, callId)), proto::parseRunToolNowResult);
}

QCoro::Task<Result<QList<proto::StashGroup>>> ServerClient::listGroups()
{
	co_return asResult(co_await request(proto::request::listGroups()), proto::parseGroupsResult);
}

QCoro::Task<Result<proto::StashGroupResult>> ServerClient::stashAll(std::optional<QString> name)
{
	co_return asResult(co_await request(proto::request::stashAll(name)), proto::parseStashAllResult);
}

QCoro::Task<Result<proto::StashGroupResult>> ServerClient::createGroup(std::optional<QString> name, QStringList sessionIds, bool stashLive)
{
	co_return asResult(co_await request(proto::request::createGroup(name, sessionIds, stashLive)), proto::parseCreateGroupResult);
}

QCoro::Task<Result<QList<proto::StashGroup>>> ServerClient::renameGroup(QString groupId, QString name)
{
	co_return asResult(co_await request(proto::request::renameGroup(groupId, name)), proto::parseGroupsResult);
}

QCoro::Task<Result<QList<proto::StashGroup>>> ServerClient::setGroupLocked(QString groupId, bool locked)
{
	co_return asResult(co_await request(proto::request::setGroupLocked(groupId, locked)), proto::parseGroupsResult);
}

QCoro::Task<Result<QList<proto::StashGroup>>> ServerClient::deleteGroup(QString groupId)
{
	co_return asResult(co_await request(proto::request::deleteGroup(groupId)), proto::parseGroupsResult);
}

QCoro::Task<Result<QList<proto::StashGroup>>> ServerClient::addToGroup(QString groupId,
                                                                       QString sessionId,
                                                                       std::optional<quint32> position,
                                                                       bool stashLive)
{
	co_return asResult(co_await request(proto::request::addToGroup(groupId, sessionId, position, stashLive)), proto::parseGroupsResult);
}

QCoro::Task<Result<QList<proto::StashGroup>>> ServerClient::moveGroupMember(std::optional<QString> fromGroupId,
                                                                            QString toGroupId,
                                                                            QString sessionId,
                                                                            quint32 position,
                                                                            bool stashLive)
{
	co_return asResult(co_await request(proto::request::moveGroupMember(fromGroupId, toGroupId, sessionId, position, stashLive)),
	                   proto::parseGroupsResult);
}

QCoro::Task<Result<QList<proto::StashGroup>>> ServerClient::removeFromGroup(QString groupId, QString sessionId)
{
	co_return asResult(co_await request(proto::request::removeFromGroup(groupId, sessionId)), proto::parseGroupsResult);
}

QCoro::Task<Result<QList<proto::StashGroup>>> ServerClient::mergeGroups(QString sourceGroupId, QString targetGroupId)
{
	co_return asResult(co_await request(proto::request::mergeGroups(sourceGroupId, targetGroupId)), proto::parseGroupsResult);
}

QCoro::Task<Result<proto::RestoreGroupResult>> ServerClient::restoreGroup(QString groupId)
{
	co_return asResult(co_await request(proto::request::restoreGroup(groupId)), proto::parseRestoreGroupResult);
}

QCoro::Task<Result<proto::RestoreGroupMemberResult>> ServerClient::restoreGroupMember(QString groupId, QString sessionId)
{
	co_return asResult(co_await request(proto::request::restoreGroupMember(groupId, sessionId)), proto::parseRestoreGroupMemberResult);
}

QCoro::Task<Result<proto::RestoreAnswer>> ServerClient::answerRestore(bool accept)
{
	co_return asResult(co_await request(proto::request::answerRestore(accept)), proto::parseRestoreAnswerResult);
}

QCoro::Task<Result<proto::UpdateStatusInfo>> ServerClient::getUpdateStatus()
{
	co_return asResult(co_await request(proto::request::getUpdateStatus()), proto::parseUpdateStatusResult);
}

QCoro::Task<Result<proto::CheckUpdateResult>> ServerClient::checkUpdate(bool force, std::optional<bool> includePrerelease)
{
	co_return asResult(co_await request(proto::request::checkUpdate(force, includePrerelease)), proto::parseCheckUpdateResult);
}

QCoro::Task<Result<proto::ReleaseListPage>> ServerClient::listReleases(std::optional<int> page,
                                                                       std::optional<int> perPage,
                                                                       std::optional<bool> includePrerelease,
                                                                       std::optional<bool> summaryOnly)
{
	co_return asResult(co_await request(proto::request::listReleases(page, perPage, includePrerelease, summaryOnly)),
	                   proto::parseReleaseListResult);
}

QCoro::Task<Result<proto::ReleaseSummary>> ServerClient::getReleaseNotes(QString tag)
{
	co_return asResult(co_await request(proto::request::getReleaseNotes(tag)), proto::parseReleaseSummaryResult);
}

QCoro::Task<Result<proto::UpdateStatusInfo>> ServerClient::applyUpdate(QString tag, std::optional<bool> includePrerelease)
{
	co_return asResult(co_await request(proto::request::applyUpdate(tag, includePrerelease)), proto::parseUpdateStatusResult);
}

QCoro::Task<Result<proto::UpdateStatusInfo>> ServerClient::ackUpdated()
{
	co_return asResult(co_await request(proto::request::ackUpdated()), proto::parseUpdateStatusResult);
}

QCoro::Task<Result<void>> ServerClient::shutdown()
{
	co_return asVoidResult(co_await request(proto::request::shutdown()));
}

void ServerClient::ResponseAwaiter::await_suspend(std::coroutine_handle<> handle)
{
	waiter = handle;
	client.m_pending.insert(id, this);
}

QCoro::Task<Result<QJsonObject>> ServerClient::request(QJsonObject body)
{
	if(m_socket.state() != QAbstractSocket::ConnectedState)
	{
		co_return std::unexpected(NotConnected);
	}
	const quint64 id = ++m_lastId;
	const auto op = body.value(u"op"_s).toString();
	const bool configReply = op == "get_config_files"_L1 || op == "preview_config_reset"_L1 || op == "save_config_file"_L1;
	body.insert(u"id"_s, static_cast<qint64>(id));
	m_socket.sendTextMessage(QString::fromUtf8(QJsonDocument(body).toJson(QJsonDocument::Compact)));
	co_return co_await ResponseAwaiter{.client = *this, .id = id, .configReply = configReply};
}

void ServerClient::onTextMessage(const QString& text)
{
	m_silence.restart();
	const QJsonDocument document = QJsonDocument::fromJson(text.toUtf8());
	if(!document.isObject())
	{
		qCWarning(lcClient) << "frame is not a JSON object";
		return;
	}

	const auto object = document.object();
	const auto id = responseId(object);
	if(object.value(u"kind"_s).toString() == "response"_L1 && (!id || !m_pending.contains(*id)))
	{
		return;
	}
	if(id && m_pending.value(*id)->configReply && !validConfigEnvelope(object))
	{
		complete(*id, std::unexpected(Failure(u"malformed response"_s)));
		return;
	}

	const auto frame = proto::parseServerFrame(object);
	if(id)
	{
		const auto* response = frame ? std::get_if<proto::ResponseFrame>(&*frame) : nullptr;
		const bool identified = response && response->id == *id && object.value(u"ok"_s).isBool();
		const bool hasResult = object.contains(u"result"_s) && !object.value(u"result"_s).isNull();
		if(!identified || (response->ok ? !response->error.isEmpty() || !response->code.isEmpty() : hasResult))
		{
			complete(*id, std::unexpected(Failure(u"malformed response"_s)));
			return;
		}
		if(response->ok)
		{
			complete(*id, response->result);
			return;
		}
		Failure error(response->error, response->code);
		error.serverRejected = true;
		complete(*id, std::unexpected(std::move(error)));
		return;
	}
	if(!frame)
	{
		// A newer backend may send frames this client does not know; they are not an error.
		qCWarning(lcClient) << (frame.error().unknown ? "ignoring unknown frame" : "malformed frame");
		return;
	}
	emit frameReceived(*frame);
}

QString ServerClient::disconnectReason() const
{
	if(!m_closeReason.isEmpty())
	{
		return m_closeReason;
	}
	if(!m_socket.closeReason().isEmpty())
	{
		return m_socket.closeReason();
	}
	return m_socket.errorString();
}

void ServerClient::onDisconnected()
{
	stopHeartbeat();
	const QString reason = disconnectReason();
	m_closeReason.clear();
	failPending(ConnectionClosed);
	finishConnecting(false);
	emit closed(reason.isEmpty() ? ConnectionClosed : reason);
}

void ServerClient::complete(quint64 id, Result<QJsonObject> result)
{
	ResponseAwaiter* awaiter = m_pending.take(id);
	if(awaiter == nullptr)
	{
		qCDebug(lcClient) << "response to no request";
		return;
	}
	awaiter->result = std::move(result);
	awaiter->waiter.resume();
}

void ServerClient::failPending(const QString& reason)
{
	// Resuming a coroutine may send a new request, so take the waiting ones out first.
	const QList<quint64> ids = m_pending.keys();
	for(const quint64 id : ids)
	{
		if(m_pending.contains(id))
		{
			complete(id, std::unexpected(reason));
		}
	}
}

} // namespace refgui::client
