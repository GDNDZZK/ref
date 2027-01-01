// Starts the real ref-gui (offscreen) against a real ref-server and checks that it opens a
// session. Nothing here calls an LLM. Everything runs in temporary state and data
// directories, and the only process stopped is the one this test started.
#include "client/instance_files.h"
#include "client/process_alive.h"
#include "proto/request.h"

#include <QDateTime>
#include <QDeadlineTimer>
#include <QDir>
#include <QEventLoop>
#include <QFile>
#include <QHostAddress>
#include <QJsonArray>
#include <QJsonDocument>
#include <QNetworkProxy>
#include <QProcess>
#include <QRegularExpression>
#include <QScopeGuard>
#include <QSet>
#include <QTcpServer>
#include <QTcpSocket>
#include <QTemporaryDir>
#include <QTimer>
#include <QWebSocket>
#include <QtTest>

#include <algorithm>
#include <filesystem>
#include <functional>
#include <limits>
#include <source_location>
#include <utility>

#ifdef Q_OS_WIN
#include <windows.h>
#include <aclapi.h>
#else
#include <fcntl.h>
#ifdef Q_OS_MACOS
#include <libproc.h>
#include <mach/mach_time.h>
#include <sys/resource.h>
#else
#include <time.h>
#include <unistd.h>
#endif
#endif

using namespace Qt::StringLiterals;
using namespace std::chrono_literals;
using namespace refgui;

namespace
{

constexpr int ProgramTimeoutMs = 60000;
constexpr int ServerStartTimeoutMs = 20000;
constexpr int ServerExitTimeoutMs = 10000;
constexpr int PollMs = 50; // between looks at the instance files

constexpr int MaxBytes = 65536;
constexpr int MaxHeader = 8192;
constexpr auto Entries = QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden | QDir::System;
const QByteArray NotFound = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const QString MissingSession = u"ref-gui: Session not found or history unavailable.\n"_s;

enum class Route { DirectReady, DirectUnknown, Auto };
enum class Child { DirectServer, ExplicitGui, AutoGui };
enum class Fault { None, Scope, Start, Identity, Http, Status, Stream, Timeout, Exit, Residual };

bool privateDir(const QString& path)
{
	const QFileInfo info(path);
	return info.isDir() && info.isReadable() && !info.isSymLink() && !info.isJunction() && info.canonicalFilePath() == path;
}

#ifdef Q_OS_WIN
// QTemporaryDir grants inheritable metadata access to Everyone even for 0700.
// The restore slot requires private ancestors. Restrict only our new, empty root.
void restrictFixtureRoot(const QString& path)
{
	const QFileInfo info(path);
	QVERIFY(info.isDir() && !info.isSymLink() && !info.isJunction());
	QVERIFY(QDir(path).entryList(Entries).isEmpty());
	const auto native = QDir::toNativeSeparators(path).toStdWString();
	HANDLE dir = CreateFileW(native.c_str(), WRITE_DAC | READ_CONTROL, FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING,
	                         FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
	QVERIFY(dir != INVALID_HANDLE_VALUE);
	auto closeDir = qScopeGuard([&] { QVERIFY(CloseHandle(dir)); });

	HANDLE token = nullptr;
	QVERIFY(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token));
	auto closeToken = qScopeGuard([&] { QVERIFY(CloseHandle(token)); });
	alignas(TOKEN_USER) BYTE user[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE]{};
	DWORD size = 0;
	QVERIFY(GetTokenInformation(token, TokenUser, user, sizeof(user), &size));

	alignas(ACL) BYTE storage[sizeof(ACL) + sizeof(ACCESS_ALLOWED_ACE) + SECURITY_MAX_SID_SIZE]{};
	auto* acl = reinterpret_cast<ACL*>(storage);
	QVERIFY(InitializeAcl(acl, sizeof(storage), ACL_REVISION));
	QVERIFY(AddAccessAllowedAceEx(acl, ACL_REVISION, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE, FILE_ALL_ACCESS,
	                              reinterpret_cast<TOKEN_USER*>(user)->User.Sid));
	const auto flags = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
	QCOMPARE(SetSecurityInfo(dir, SE_FILE_OBJECT, flags, nullptr, nullptr, acl, nullptr), DWORD(ERROR_SUCCESS));
}
#endif

bool singleFile(const QFileInfo& info)
{
	std::error_code error;
	return info.isFile() && !info.isSymLink() && info.canonicalFilePath() == info.absoluteFilePath()
	    && std::filesystem::hard_link_count(info.filesystemFilePath(), error) == 1 && !error;
}

QByteArray evidenceFile(const QString& path)
{
	QFile file(path);
	if(!singleFile(QFileInfo(path)) || !file.open(QIODevice::ReadOnly) || file.size() > MaxBytes)
	{
		return {};
	}
	const QByteArray bytes = file.read(MaxBytes + 1);
	return file.error() == QFileDevice::NoError && file.atEnd() && bytes.size() == file.size() && bytes.size() <= MaxBytes ? bytes : QByteArray{};
}

// QJsonObject silently folds duplicate names. Check escaped names at each nesting level
// before asking Qt to validate the complete document. All numeric evidence here is integral.
bool evidenceObject(const QByteArray& bytes, QJsonObject& out)
{
	if(bytes.isEmpty() || bytes.size() > MaxBytes || !bytes.isValidUtf8())
	{
		return false;
	}
	QList<QSet<QString>> levels;
	for(qsizetype i = 0; i < bytes.size(); ++i)
	{
		const char ch = bytes.at(i);
		if(ch == '{' || ch == '[')
		{
			if(levels.size() == 16)
			{
				return false;
			}
			levels.emplaceBack();
		}
		else if(ch == '}' || ch == ']')
		{
			if(levels.isEmpty())
			{
				return false;
			}
			levels.removeLast();
		}
		else if(ch == '"')
		{
			const qsizetype begin = i;
			while(++i < bytes.size() && bytes.at(i) != '"')
			{
				if(bytes.at(i) == '\\')
				{
					++i;
				}
			}
			if(i >= bytes.size() || levels.isEmpty())
			{
				return false;
			}
			qsizetype next = i + 1;
			while(next < bytes.size() && QByteArrayView(" \t\r\n").contains(bytes.at(next)))
			{
				++next;
			}
			if(next < bytes.size() && bytes.at(next) == ':')
			{
				const auto key = QJsonValue::fromJson(bytes.mid(begin, i - begin + 1));
				if(!key.isString() || levels.last().contains(key.toString()))
				{
					return false;
				}
				levels.last().insert(key.toString());
			}
		}
		else if(ch == '.' || ch == 'E' || (ch == 'e' && i && bytes.at(i - 1) >= '0' && bytes.at(i - 1) <= '9'))
		{
			return false;
		}
	}
	const QJsonDocument doc = QJsonDocument::fromJson(bytes);
	if(!levels.isEmpty() || !doc.isObject())
	{
		return false;
	}
	out = doc.object();
	return true;
}

// Necessary local identity checks, not a replacement for the isolated runner's
// creation/exit and socket attribution (in particular for the detached child).
qint64 birthFloor()
{
#ifdef Q_OS_LINUX
	timespec now{};
	const long hz = sysconf(_SC_CLK_TCK);
	if(hz <= 0 || clock_gettime(CLOCK_BOOTTIME, &now) != 0)
	{
		return -1;
	}
	return now.tv_sec * hz + now.tv_nsec * hz / 1000000000;
#elif defined(Q_OS_MACOS)
	// Match ri_proc_start_abstime, not a wall-clock estimate of process birth.
	return static_cast<qint64>(mach_absolute_time());
#else
	return QDateTime::currentMSecsSinceEpoch();
#endif
}

qint64 serverBirth(quint32 pid)
{
	QString image;
	qint64 birth = -1;
#ifdef Q_OS_WIN
	HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
	if(!process)
	{
		return -1;
	}
	auto close = qScopeGuard([&] { CloseHandle(process); });
	wchar_t path[32768];
	DWORD size = 32768;
	FILETIME created{}, exited{}, kernel{}, user{};
	if(!QueryFullProcessImageNameW(process, 0, path, &size) || !GetProcessTimes(process, &created, &exited, &kernel, &user))
	{
		return -1;
	}
	image = QString::fromWCharArray(path, static_cast<qsizetype>(size));
	birth = ((static_cast<qint64>(created.dwHighDateTime) << 32) | created.dwLowDateTime) / 10000 - 11644473600000LL;
#elif defined(Q_OS_MACOS)
	char path[PROC_PIDPATHINFO_MAXSIZE]{};
	rusage_info_v0 info{};
	const int id = static_cast<int>(pid);
	if(id <= 0 || proc_pidpath(id, path, sizeof(path)) <= 0 || proc_pid_rusage(id, RUSAGE_INFO_V0, reinterpret_cast<rusage_info_t*>(&info)) != 0)
	{
		return -1;
	}
	image = QFile::decodeName(path);
	birth = static_cast<qint64>(info.ri_proc_start_abstime);
#elif defined(Q_OS_LINUX)
	const QString dir = u"/proc/%1/"_s.arg(pid);
	QFile procStat(dir + u"stat"_s);
	if(!procStat.open(QIODevice::ReadOnly))
	{
		return -1;
	}
	const QByteArray line = procStat.read(4096);
	// Field 22, counting from the state after the (possibly space-containing) comm.
	birth = line.mid(line.lastIndexOf(')') + 2).split(' ').value(19).toLongLong();
	image = QFileInfo(dir + u"exe"_s).symLinkTarget();
#else
	Q_UNUSED(pid)
#endif
	const QFileInfo expected(QStringLiteral(REF_SERVER_BINARY));
	std::error_code error;
	const bool matches = std::filesystem::equivalent(QFileInfo(image).filesystemFilePath(), expected.filesystemFilePath(), error);
	return matches && !error ? birth : -1;
}

bool nonInheritable(qintptr descriptor)
{
#ifdef Q_OS_WIN
	HANDLE handle = reinterpret_cast<HANDLE>(descriptor);
	DWORD flags = 0;
	return SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) && GetHandleInformation(handle, &flags) && !(flags & HANDLE_FLAG_INHERIT);
#else
	const int flags = fcntl(static_cast<int>(descriptor), F_GETFD);
	return flags >= 0 && (flags & FD_CLOEXEC) != 0;
#endif
}

struct Run
{
	int exitCode = -1;
	QString out;
	QString err;
	bool finished = false;
	bool started = false;
	bool normal = false;
	bool streamsOk = true;
	QByteArray stdoutBytes, stderrBytes;

	void drain(QProcess& process)
	{
		const auto append = [&](QByteArray& to, const QByteArray& chunk) {
			if(chunk.size() > MaxBytes - to.size())
			{
				streamsOk = false;
				return;
			}
			to += chunk;
		};
		append(stdoutBytes, process.readAllStandardOutput());
		append(stderrBytes, process.readAllStandardError());
	}
};

struct StartupCase : QObject
{
	Route route = Route::Auto;
	QString root, work, state, data, config, tmp, instances;
	QTcpServer listener;
	QTcpSocket* http = nullptr; // owned by listener
	QWebSocket control;
	QEventLoop loop;
	QDeadlineTimer deadline;
	Run serverRun;
	Fault fault = Fault::None;
	std::optional<proto::InstanceInfo> instance;
	QJsonObject record;
	QByteArray header;
	qint64 launch = 0, floor = 0, birth = 0, checked = 0, broadcast = 0, written = 0;
	int id = 0, pending = 0;
	bool held = false, hello = false, replied = false, httpClosed = false, closing = false;
	bool proved = false, closed = false, stopping = false, exited = false;

	void fail(Fault why, std::source_location where = std::source_location::current())
	{
		if(fault == Fault::None)
		{
			fault = why;
			// Keep the first failing check, never the instance record, HTTP headers or RPC bodies.
			qInfo() << "Startup proof failed at tst_app_smoke.cpp line" << where.line()
			        << "rpc" << id << "pending" << pending << "http held/replied/closed" << held << replied << httpClosed
			        << "ws closing/state/error" << closing << control.state() << control.error();
			loop.quit();
		}
	}

	bool pump(QDeadlineTimer until, const std::function<bool()>& done);
	bool observeInstance(qint64 directPid);
	bool sameServer() const;
	bool awaitProof(QProcess& starter);
	bool autoGone();
	bool awaitAutoExit(QDeadlineTimer until);
	bool listen();
	void onHttp();
	void advance();
	void sendRequest(QJsonObject body);
	void onFrame(const QString& text);
	bool checkCache() const;
	bool checkLog() const;
	bool finish();
	void release();
};

bool StartupCase::pump(QDeadlineTimer until, const std::function<bool()>& done)
{
	QTimer poll, end;
	poll.setInterval(PollMs);
	end.setSingleShot(true);
	end.setTimerType(Qt::PreciseTimer);
	connect(&poll, &QTimer::timeout, &loop, &QEventLoop::quit);
	connect(&end, &QTimer::timeout, &loop, &QEventLoop::quit);
	poll.start();
	end.start(static_cast<int>(until.remainingTime()));
	while(!until.hasExpired())
	{
		const bool reached = done();
		if(until.hasExpired())
		{
			break;
		}
		if(reached)
		{
			return true;
		}
		if(loop.exec() != 0)
		{
			break;
		}
	}
	fail(Fault::Timeout);
	return false;
}

bool StartupCase::sameServer() const
{
	if(!instance || !privateDir(state) || !privateDir(instances) || !client::processIsAlive(instance->pid) || serverBirth(instance->pid) != birth)
	{
		return false;
	}
	const QDir dir(instances);
	auto files = dir.entryList(Entries);
	if(route == Route::Auto && files.removeOne(u".spawn.lock"_s) && !singleFile(QFileInfo(dir, u".spawn.lock"_s)))
	{
		return false;
	}
	const QString name = u"%1.json"_s.arg(instance->pid);
	QJsonObject current;
	return files == QStringList{name} && evidenceObject(evidenceFile(dir.filePath(name)), current) && current == record;
}

bool StartupCase::observeInstance(qint64 directPid)
{
	if(!privateDir(state) || (route == Route::Auto) != (directPid == 0))
	{
		fail(Fault::Scope);
		return false;
	}
	if(!QFileInfo::exists(instances))
	{
		return false;
	}
	if(!privateDir(instances))
	{
		fail(Fault::Identity);
		return false;
	}
	const QDir dir(instances);
	auto files = dir.entryList(Entries);
	if(route == Route::Auto && files.removeOne(u".spawn.lock"_s) && !singleFile(QFileInfo(dir, u".spawn.lock"_s)))
	{
		fail(Fault::Identity);
		return false;
	}
	if(files.isEmpty() || (files.size() == 1 && QRegularExpression(u"^\\.[0-9]+\\.json\\.tmp-[0-9a-f]{8}\\z"_s).match(files.first()).hasMatch()))
	{
		return false; // write_atomic has not published yet
	}
	if(files.size() != 1 || !QRegularExpression(u"^[0-9]+\\.json\\z"_s).match(files.first()).hasMatch()
	   || !evidenceObject(evidenceFile(dir.filePath(files.first())), record))
	{
		fail(Fault::Identity);
		return false;
	}
	const qint64 pid = record.value(u"pid"_s).toInteger();
	const int port = record.value(u"port"_s).toInt();
	const qint64 started = record.value(u"started_at"_s).toInteger();
	const QString token = record.value(u"token"_s).toString();
	const QString observer = record.value(u"observer_token"_s).toString();
	const QRegularExpression generated(u"^[a-f0-9]{32}\\z"_s);
	const QRegularExpression version(u"^[0-9]+\\.[0-9]+\\.[0-9]+(?:-[a-zA-Z0-9.-]+)?(?:\\+[a-zA-Z0-9.-]+)?\\z"_s);
	const QJsonArray hosts{u"127.0.0.1"_s, u"::1"_s, u"localhost"_s};
	if(record.size() != 9 || pid <= 0 || pid > 0xffffffffLL || files.first() != u"%1.json"_s.arg(pid) || (directPid && pid != directPid)
	   || started < launch || started > QDateTime::currentMSecsSinceEpoch() || port <= 0 || port > 65535 || port == listener.serverPort()
	   || record.value(u"bind"_s).toString() != u"127.0.0.1"_s || record.value(u"allow_hosts"_s).toArray() != hosts
	   || record.value(u"idle_timeout"_s).toInteger(-2) != (directPid ? -1 : 0) || !version.match(record.value(u"version"_s).toString()).hasMatch()
	   || observer == token || !generated.match(observer).hasMatch() || (directPid ? token != u"smoke-token"_s : !generated.match(token).hasMatch()))
	{
		fail(Fault::Identity);
		return false;
	}
	birth = serverBirth(static_cast<quint32>(pid));
	if(birth <= 0)
	{
		fail(Fault::Identity);
		return false;
	}
	if(floor <= 0 || birth < floor || birth > birthFloor())
	{
		fail(Fault::Identity);
		return false;
	}
	const auto live = client::liveInstances(instances);
	if(live.size() != 1 || live.first().pid != pid || live.first().port != port || live.first().token != token
	   || live.first().startedAt != started || live.first().bind != u"127.0.0.1"_s)
	{
		fail(Fault::Identity);
		return false;
	}
	instance = live.first();
	if(!sameServer())
	{
		fail(Fault::Identity);
		return false;
	}
	control.open(QUrl(u"ws://127.0.0.1:%1/"_s.arg(port)));
	return true;
}

bool StartupCase::awaitProof(QProcess& starter)
{
	const bool done = pump(deadline, [&] {
		if(!proved && starter.state() == QProcess::NotRunning)
		{
			fail(Fault::Exit);
		}
		if(fault == Fault::None && starter.state() == QProcess::Running && !instance)
		{
			observeInstance(route == Route::Auto ? 0 : starter.processId());
		}
		advance();
		return proved || fault != Fault::None;
	});
	return done && proved && fault == Fault::None;
}

bool StartupCase::listen()
{
	listener.setProxy(QNetworkProxy(QNetworkProxy::NoProxy));
	control.setProxy(QNetworkProxy(QNetworkProxy::NoProxy));
	control.setMaxAllowedIncomingFrameSize(MaxBytes);
	control.setMaxAllowedIncomingMessageSize(MaxBytes);
	connect(&control, &QWebSocket::connected, this, [this] {
		if(!sameServer() || control.peerAddress() != QHostAddress::LocalHost || control.peerPort() != instance->port)
		{
			fail(Fault::Identity);
			return;
		}
		sendRequest(proto::request::hello(u"ref-server-cli"_s, work, instance->token));
	});
	connect(&control, &QWebSocket::textMessageReceived, this, &StartupCase::onFrame);
	connect(&control, &QWebSocket::binaryMessageReceived, this, [this] { fail(Fault::Status); });
	connect(&control, &QWebSocket::errorOccurred, this, [this] { fail(Fault::Status); });
	connect(&control, &QWebSocket::disconnected, this, [this] {
		if(!closing || pending || control.bytesToWrite() || control.closeCode() != QWebSocketProtocol::CloseCodeNormal)
		{
			fail(Fault::Status);
		}
		else if(fault == Fault::None && sameServer() && !deadline.hasExpired())
		{
			proved = true;
			loop.quit();
		}
		else
		{
			fail(Fault::Identity);
		}
	});
	connect(&listener, &QTcpServer::acceptError, this, [this] { fail(Fault::Http); });
	connect(&listener, &QTcpServer::newConnection, this, [this] {
		auto* peer = listener.nextPendingConnection();
		if(!peer || http || peer->peerAddress() != QHostAddress::LocalHost || !nonInheritable(peer->socketDescriptor()))
		{
			fail(Fault::Http);
			if(peer)
			{
				peer->abort();
			}
			return;
		}
		http = peer;
		http->setReadBufferSize(MaxHeader + 1);
		connect(http, &QTcpSocket::readyRead, this, &StartupCase::onHttp);
		connect(http, &QTcpSocket::errorOccurred, this, [this](QAbstractSocket::SocketError error) {
			if(error != QAbstractSocket::RemoteHostClosedError || written != NotFound.size())
			{
				fail(Fault::Http);
			}
		});
		connect(http, &QTcpSocket::bytesWritten, this, [this](qint64 count) {
			written += count;
			if(written == NotFound.size())
			{
				http->disconnectFromHost();
			}
		});
		connect(http, &QTcpSocket::disconnected, this, [this] {
			if(!replied || written != NotFound.size() || http->bytesAvailable() || http->bytesToWrite())
			{
				fail(Fault::Http);
				return;
			}
			httpClosed = true;
			advance();
		});
		onHttp();
		loop.quit();
	});
	return listener.listen(QHostAddress::LocalHost, 0) && listener.serverAddress() == QHostAddress::LocalHost && listener.serverPort() != 0
	    && nonInheritable(listener.socketDescriptor());
}

void StartupCase::onHttp()
{
	if(held || fault != Fault::None)
	{
		fail(Fault::Http);
		return;
	}
	header += http->readAll();
	if(header.size() > MaxHeader)
	{
		fail(Fault::Http);
		return;
	}
	const qsizetype end = header.indexOf("\r\n\r\n");
	if(end < 0)
	{
		return;
	}
	auto lines = header.left(end + 2).split('\n');
	if(end + 4 != header.size() || lines.takeFirst() != "GET /index.json HTTP/1.1\r" || !lines.takeLast().isEmpty())
	{
		fail(Fault::Http);
		return;
	}
	QSet<QByteArray> seen;
	for(const QByteArray& line : std::as_const(lines))
	{
		const qsizetype colon = line.indexOf(": ");
		if(colon < 1 || line.size() <= colon + 3 || !line.endsWith('\r'))
		{
			fail(Fault::Http);
			return;
		}
		const QByteArray key = line.left(colon).toLower();
		const QByteArray value = line.mid(colon + 2).chopped(1);
		if(seen.contains(key) || value.trimmed() != value || std::ranges::any_of(value, [](char ch) { return ch < ' ' || ch > '~'; })
		   || !(key == "host" || key == "accept" || key == "accept-encoding" || key == "user-agent")
		   || (key == "accept" && value != "*/*") || (key == "user-agent" && !value.startsWith("ref/"))
		   || (key == "host" && value != "127.0.0.1:" + QByteArray::number(listener.serverPort())))
		{
			fail(Fault::Http);
			return;
		}
		seen.insert(key);
	}
	if(!seen.contains("host"))
	{
		fail(Fault::Http);
		return;
	}
	held = true;
	advance();
}

void StartupCase::sendRequest(QJsonObject body)
{
	if(fault != Fault::None || pending || closing || id < 0 || id == (std::numeric_limits<int>::max)() || !sameServer() || deadline.hasExpired())
	{
		fail(Fault::Status);
		return;
	}
	pending = ++id;
	body.insert(u"id"_s, pending);
	const QByteArray text = QJsonDocument(body).toJson(QJsonDocument::Compact);
	if(control.sendTextMessage(QString::fromUtf8(text)) != text.size())
	{
		fail(Fault::Status);
	}
}

void StartupCase::advance()
{
	if(fault != Fault::None || !held || !hello || pending || closing || checked > 0 || (replied && !httpClosed))
	{
		return;
	}
	sendRequest(proto::request::getUpdateStatus());
}

bool emptyStatus(const QJsonObject& status, const QString& version)
{
	const auto optionalString = [](const QJsonValue& value) { return value.isNull() || value.isString(); };
	const auto time = status.value(u"checked_at"_s);
	return status.size() == 16 && status.value(u"current_version"_s) == version && status.value(u"is_release_build"_s).isBool()
	    && optionalString(status.value(u"release_target"_s)) && optionalString(status.value(u"cannot_apply_reason"_s))
	    && status.value(u"latest_version"_s).isNull() && status.value(u"latest_tag"_s).isNull() && status.value(u"latest_url"_s).isNull()
	    && status.value(u"latest_prerelease"_s) == QJsonValue(false) && status.value(u"has_update"_s) == QJsonValue(false)
	    && status.value(u"can_apply_update"_s) == QJsonValue(false) && status.value(u"phase"_s) == u"idle"_s
	    && status.value(u"downloaded_bytes"_s).toInteger(-1) == 0 && status.value(u"total_bytes"_s).isNull()
	    && status.value(u"error"_s).isNull() && status.value(u"just_updated_from"_s).isNull() && (time.isNull() || time.toInteger() > 0);
}

void StartupCase::onFrame(const QString& text)
{
	QJsonObject frame;
	if(fault != Fault::None || deadline.hasExpired() || !evidenceObject(text.toUtf8(), frame))
	{
		fail(Fault::Status);
		return;
	}
	const QString version = record.value(u"version"_s).toString();
	const QString kind = frame.value(u"kind"_s).toString();
	// The only broadcasts possible before the first session in a cold root. Neither
	// can consume an id, release the held HTTP request or prove the postcondition.
	if(kind == u"sessions"_s && frame.size() == 2 && frame.value(u"sessions"_s) == QJsonValue(QJsonArray{}))
	{
		return;
	}
	if(kind == u"update_status"_s && frame.size() == 2 && replied && emptyStatus(frame.value(u"status"_s).toObject(), version))
	{
		const auto time = frame.value(u"status"_s).toObject().value(u"checked_at"_s).toInteger();
		if(broadcast || time <= 0 || (checked && time != checked))
		{
			fail(Fault::Status);
			return;
		}
		broadcast = time;
		advance();
		return;
	}
	if(!pending || frame.size() != 5 || kind != u"response"_s || frame.value(u"id"_s).toInteger() != pending
	   || frame.value(u"ok"_s) != QJsonValue(true) || !frame.value(u"error"_s).isNull() || !frame.value(u"result"_s).isObject())
	{
		fail(Fault::Status);
		return;
	}
	pending = 0;
	const QJsonObject result = frame.value(u"result"_s).toObject();
	if(id == 1)
	{
		QJsonObject visible = record;
		visible.remove(u"token"_s);
		visible.remove(u"observer_token"_s);
		// Only readonly connections get a readonly field; full connections get restore_offer.
		if(result.size() != 5 || result.value(u"protocol"_s).toInt() != proto::ProtocolVersion || result.value(u"server_version"_s) != version
		   || result.value(u"instance"_s).toObject() != visible || !result.value(u"restore_offer"_s).isNull() || result.value(u"cwd"_s) != work)
		{
			fail(Fault::Identity);
			return;
		}
		hello = true;
		advance();
		return;
	}

	if(checked > 0)
	{
		// Only the Ping following the final status can be outstanding now.
		if(!result.isEmpty() || closing || !httpClosed || !sameServer() || fault != Fault::None || deadline.hasExpired())
		{
			fail(Fault::Status);
			return;
		}
		closing = true;
		control.close();
		return;
	}

	const QJsonObject status = result.value(u"status"_s).toObject();
	if(result.size() != 1 || !emptyStatus(status, version))
	{
		const auto handoff = u"Cannot verify the update handoff. Inspect update state before retrying."_s;
		qInfo() << "Unexpected update status: result/status fields, idle, handoff error" << result.size() << status.size()
		        << (status.value(u"phase"_s) == u"idle"_s) << (status.value(u"error"_s) == handoff);
		fail(Fault::Status);
		return;
	}
	const QJsonValue timestamp = status.value(u"checked_at"_s);
	if(id == 2)
	{
		const QFileInfo cache(QDir(state), u"update-check.json"_s);
		if(!timestamp.isNull() || cache.exists() || cache.isSymLink() || !sameServer() || !held || replied || http->bytesAvailable()
		   || http->state() != QAbstractSocket::ConnectedState || deadline.hasExpired())
		{
			fail(Fault::Status);
			return;
		}
		replied = true;
		if(http->write(NotFound) != NotFound.size())
		{
			fail(Fault::Http);
		}
		return;
	}
	if(timestamp.isNull())
	{
		return; // check again on the next poll or broadcast, never renew the deadline
	}
	checked = timestamp.toInteger();
	if(!httpClosed || (broadcast && checked != broadcast) || checked < instance->startedAt || checked > QDateTime::currentMSecsSinceEpoch()
	   || !checkCache() || deadline.hasExpired())
	{
		fail(Fault::Status);
		return;
	}
	// Read through one more ordered RPC response instead of closing on the last status.
	sendRequest(proto::request::ping());
}

bool StartupCase::checkCache() const
{
	QJsonObject cache;
	const QString version = record.value(u"version"_s).toString().section(u'+', 0, 0);
	const QString pre = version.section(u'-', 1).toLower();
	const bool prerelease = !pre.isEmpty() && pre != u"dev"_s && !pre.startsWith(u"dev."_s);
	return checked > 0 && privateDir(state) && QDir(state).entryList({u"update-check.tmp*"_s, u".update-check.json.tmp-*"_s}, Entries).isEmpty()
	    && evidenceObject(evidenceFile(QDir(state).filePath(u"update-check.json"_s)), cache) && cache.size() == 6
	    && cache.value(u"checked_at"_s).toInteger() == checked && cache.value(u"include_prerelease"_s) == QJsonValue(prerelease)
	    && cache.value(u"etag_index"_s).isNull() && cache.value(u"cached_index"_s).isNull()
	    && cache.value(u"cached_latest_all"_s).isNull() && cache.value(u"cached_latest_stable"_s).isNull();
}

bool StartupCase::checkLog() const
{
	const QDir logs(QDir(state).filePath(u"logs"_s));
	const QString name = u"server-%1.log"_s.arg(instance->pid);
	if(!privateDir(logs.path()) || logs.entryList(Entries) != QStringList{name})
	{
		return false;
	}
	const QByteArray log = evidenceFile(logs.filePath(name));
	const int frontends = route == Route::DirectReady ? 3 : 1;
	if(!log.isValidUtf8() || !log.endsWith('\n') || log.contains(" ERROR ") || log.contains(" WARN ") || log.count("ref-server listening") != 1
	   || log.count("client=\"ref-server-cli\"") != 1 || log.count("client=\"ref-gui\"") != frontends)
	{
		return false;
	}

	// The hub logs the idle cause before main logs the shutdown itself. Compare
	// line positions, not timestamps; unrelated events may appear in between.
	const QRegularExpression info(u"^\\S+ +INFO +(ref_server|ref_server::hub): (.*)\\z"_s);
	const auto lines = QString::fromUtf8(log).chopped(1).split(u'\n');
	QList<qsizetype> idle, term, shutdown, bye;
	for(qsizetype i = 0; i < lines.size(); ++i)
	{
		const auto match = info.match(lines.at(i));
		if(!match.hasMatch())
		{
			continue;
		}
		const auto message = match.capturedView(2);
		if(match.capturedView(1) == u"ref_server::hub")
		{
			if(message == u"last frontend left; idle timeout 0 => shutting down")
			{
				idle.append(i);
			}
		}
		else if(message == u"SIGTERM")
		{
			term.append(i);
		}
		else if(message == u"SIGINT" || message == u"SIGHUP" || message == u"CTRL_BREAK" || message == u"CTRL_CLOSE" || message == u"CTRL_SHUTDOWN")
		{
			return false;
		}
		else if(message == u"shutting down")
		{
			shutdown.append(i);
		}
		else if(message == u"bye")
		{
			bye.append(i);
		}
	}
	if(log.count("shutting down") != idle.size() + shutdown.size())
	{
		return false;
	}
#ifdef Q_OS_WIN
	if(route != Route::Auto)
	{
		return idle.isEmpty() && term.isEmpty() && shutdown.isEmpty() && bye.isEmpty(); // killed via the held QProcess
	}
#endif
	if(shutdown.size() != 1 || bye.size() != 1 || shutdown.first() >= bye.first() || bye.first() != lines.size() - 1 || !log.endsWith("bye\n"))
	{
		return false;
	}
	if(route == Route::Auto)
	{
		return idle.size() == 1 && term.isEmpty() && idle.first() < shutdown.first();
	}
	return idle.isEmpty() && term.size() == 1 && term.first() < shutdown.first();
}

bool StartupCase::autoGone()
{
	if(fault != Fault::None)
	{
		return false;
	}
	if(route != Route::Auto || !proved || !instance || birth <= 0 || record.isEmpty() || instances != client::instancesDirectory()
	   || !privateDir(root) || !privateDir(state) || !privateDir(instances))
	{
		fail(Fault::Scope);
		return false;
	}

	const bool alive = client::processIsAlive(instance->pid);
	if(alive)
	{
		// The image can disappear during exit; that alone does not prove death.
		const qint64 current = serverBirth(instance->pid);
		if(current >= 0 && current != birth)
		{
			fail(Fault::Identity);
			return false;
		}
	}

	// liveInstances() removes stale records. Inspect every entry first, even
	// those it would skip, and never wait for a dead process's debris to go away.
	const QDir dir(instances);
	const QFileInfo original(dir, u"%1.json"_s.arg(instance->pid));
	bool sawLock = false, sawRecord = false;
	std::error_code error;
	std::filesystem::directory_iterator it(QFileInfo(instances).filesystemFilePath(), error), end;
	for(; !error && it != end; it.increment(error))
	{
		const auto name = it->path().filename();
		std::error_code statusError;
		const auto status = it->symlink_status(statusError);
		const bool regular = !statusError && std::filesystem::is_regular_file(status);
		if(!sawLock && name == ".spawn.lock" && regular && singleFile(QFileInfo(dir, u".spawn.lock"_s)))
		{
			sawLock = true;
			continue;
		}
		if(!alive || sawRecord || name != original.filesystemFilePath().filename())
		{
			fail(Fault::Residual);
			return false;
		}
		sawRecord = true;
		// The live server may unlink the record between enumeration and open.
		const auto removed = [&](std::filesystem::file_status entry) {
			return entry.type() == std::filesystem::file_type::not_found && (!statusError || statusError == std::errc::no_such_file_or_directory);
		};
		if(removed(status))
		{
			continue;
		}
		const QByteArray bytes = regular ? evidenceFile(original.filePath()) : QByteArray{};
		if(regular && bytes.isEmpty() && removed(std::filesystem::symlink_status(it->path(), statusError)))
		{
			continue;
		}
		QJsonObject current;
		if(!evidenceObject(bytes, current) || current != record)
		{
			fail(Fault::Identity);
			return false;
		}
	}
	if(error)
	{
		fail(Fault::Residual);
		return false;
	}
	if(alive)
	{
		return false; // require a fresh enumeration after observing death
	}
	if(client::processIsAlive(instance->pid))
	{
		fail(Fault::Identity);
		return false;
	}
	return true;
}

bool StartupCase::awaitAutoExit(QDeadlineTimer until)
{
	const bool done = pump(until, [&] {
		if(fault != Fault::None)
		{
			return true;
		}
		const bool gone = autoGone();
		return gone || fault != Fault::None;
	});
	return done && fault == Fault::None && !until.hasExpired();
}

void StartupCase::release()
{
	if(closed)
	{
		return;
	}
	listener.disconnect(this);
	control.disconnect(this);
	if(http)
	{
		http->disconnect(this);
		http->abort();
	}
	control.abort();
	listener.close();
}

bool StartupCase::finish()
{
	if(closed || !exited || !proved || !instance || !privateDir(root) || !privateDir(state) || !privateDir(instances)
	   || !privateDir(data) || !privateDir(config) || !privateDir(work) || !privateDir(tmp) || QDir(root).entryList(Entries).size() != 5)
	{
		return false;
	}
	// Consume already queued connections as well as those seen during the waits.
	QCoreApplication::processEvents();
	const QDir dir(instances);
	auto files = dir.entryList(Entries);
	if(route == Route::Auto && files.removeOne(u".spawn.lock"_s) && !singleFile(QFileInfo(dir, u".spawn.lock"_s)))
	{
		fail(Fault::Residual);
	}
#ifdef Q_OS_WIN
	if(route != Route::Auto && !files.isEmpty())
	{
		QJsonObject stale;
		const QString name = u"%1.json"_s.arg(instance->pid);
		if(files != QStringList{name} || client::processIsAlive(instance->pid) || !evidenceObject(evidenceFile(dir.filePath(name)), stale)
		   || stale != record || !QFile::remove(dir.filePath(name)))
		{
			fail(Fault::Residual);
		}
		files = QDir(instances).entryList(Entries);
	}
#endif
	if(!files.isEmpty() || !checkCache() || !checkLog() || !held || !httpClosed || written != NotFound.size() || http->bytesAvailable()
	   || http->state() != QAbstractSocket::UnconnectedState || control.state() != QAbstractSocket::UnconnectedState || pending
	   || !listener.isListening() || listener.hasPendingConnections())
	{
		fail(Fault::Residual);
	}
	release();
	closed = true;
	return fault == Fault::None;
}

void watch(QProcess& process, Run& run, StartupCase* c)
{
	const auto drain = [&process, &run] { run.drain(process); };
	QObject::connect(&process, &QProcess::readyReadStandardOutput, &process, drain);
	QObject::connect(&process, &QProcess::readyReadStandardError, &process, drain);
	QObject::connect(&process, &QProcess::started, &process, [&run, c] {
		run.started = true;
		if(c)
		{
			c->loop.quit();
		}
	});
	QObject::connect(&process, &QProcess::errorOccurred, &process, [&run, c](QProcess::ProcessError error) {
#ifdef Q_OS_WIN
		if(c && &run == &c->serverRun && c->stopping && error == QProcess::Crashed)
		{
			return;
		}
#endif
		run.streamsOk = false;
		if(c)
		{
			c->fail(error == QProcess::FailedToStart ? Fault::Start : Fault::Stream);
		}
	});
	QObject::connect(&process, &QProcess::finished, &process, [&run, c, drain](int, QProcess::ExitStatus status) {
		drain();
		run.finished = true;
		run.normal = status == QProcess::NormalExit;
		if(c)
		{
			if((&run == &c->serverRun && !c->stopping) || (c->route == Route::Auto && !c->proved))
			{
				c->fail(Fault::Exit);
			}
			c->loop.quit();
		}
	});
}

// Stops the server process a test started. On Windows QProcess::terminate() only posts WM_CLOSE,
// which a console program never receives, so the process is killed there.
bool stopServer(QProcess& server, StartupCase& c)
{
	if(c.stopping || server.state() == QProcess::NotRunning)
	{
		return false;
	}
	const QDeadlineTimer until(ServerExitTimeoutMs, Qt::PreciseTimer);
	const bool live = server.state() == QProcess::Running && c.sameServer() && c.instance->pid == server.processId();
	c.stopping = true;
#ifdef Q_OS_WIN
	server.kill();
#else
	server.terminate();
#endif
	c.exited = c.pump(until, [&] { return server.state() == QProcess::NotRunning; });
	auto& run = c.serverRun;
	run.drain(server);
	if(!live || !c.exited || !run.started || !run.finished || !run.streamsOk || !run.stdoutBytes.isEmpty() || until.hasExpired())
	{
		return false;
	}
#ifdef Q_OS_WIN
	if(run.normal)
#else
	if(!run.normal || server.exitCode() != 0)
#endif
	{
		return false;
	}
	const auto expected = u"ref-server listening on ws://127.0.0.1:%1 (pid %2)\n"_s.arg(c.instance->port).arg(c.instance->pid);
	return run.stderrBytes == expected.toUtf8() && c.fault == Fault::None;
}

bool cleanEnvironment(const QProcessEnvironment& env)
{
	const QStringList forbidden{u"REF_UPDATE_API_BASE"_s, u"REF_CONFIG"_s, u"OPENCODE_CONFIG"_s, u"OPENCODE_CONFIG_DIR"_s,
	                            u"REF_OBSERVER_TOKEN"_s, u"REF_LOG"_s, u"HTTP_PROXY"_s, u"HTTPS_PROXY"_s, u"ALL_PROXY"_s,
	                            u"NO_PROXY"_s, u"LD_PRELOAD"_s, u"DYLD_INSERT_LIBRARIES"_s, u"QT_LOGGING_CONF"_s};
	return std::ranges::none_of(env.keys(), [&](const QString& key) { return forbidden.contains(key.toUpper()); });
}

// Check both streams before returning to the unchanged business assertions. The
// precise Qt handshake diagnostic is platform/locale dependent; the runner must
// additionally compare the frozen full transcript, including output sent to null.
bool expectedGui(const Run& run, const QStringList& args)
{
	if(!run.started || !run.normal || !run.finished || !run.streamsOk || !run.stdoutBytes.isValidUtf8() || !run.stderrBytes.isValidUtf8()
	   || run.stdoutBytes.contains('\0') || run.stderrBytes.contains('\0') || run.out.contains(u'\r') || run.err.contains(u'\r'))
	{
		return false;
	}
	if(args.contains(u"wrong"_s))
	{
		return run.exitCode == 1 && run.out.isEmpty() && run.err.startsWith(u"ref-gui: "_s) && run.err.endsWith(u'\n') && run.err.count(u'\n') == 1
		    && run.err.contains(u"cannot connect to %1: "_s.arg(args.at(1)));
	}
	if(args.contains(u"ses_does_not_exist"_s))
	{
		return run.exitCode == 1 && run.out.isEmpty() && run.err == MissingSession;
	}
	if(args.first() == u"--model"_s || args.first() == u"/this/does/not/exist"_s)
	{
		const auto reason = args.first() == u"--model"_s ? u"invalid --model \"nonsense\"; expected provider/model[#variant]"_s
		                                                : u"/this/does/not/exist: not a directory"_s;
		return run.exitCode == 2 && run.out.isEmpty() && run.err == u"ref-gui: %1\nTry 'ref-gui --help'.\n"_s.arg(reason);
	}
	if(run.exitCode != 0 || !run.err.isEmpty())
	{
		return false;
	}
	if(args.first() == u"--help"_s || args.first() == u"-V"_s)
	{
		return !run.out.isEmpty() && run.out.endsWith(u'\n');
	}
	if(args.contains(u"-c"_s) || args.contains(u"-s"_s))
	{
		return QRegularExpression(u"^attached ses_[0-9a-f]{12}[0-9A-Za-z]{8}\n\\z"_s).match(run.out).hasMatch();
	}
	return args.contains(u"--smoke"_s) && run.out == u"ready\n"_s;
}

}

class TestAppSmoke : public QObject
{
	Q_OBJECT

private slots:
	void initTestCase();
	void mockBackendStartsReadyWithoutAutoSession();
	void explicitServerSupportsReadyContinueAndAttach();
	void explicitServerRejectsUnknownSession();
	void startsTheBackendItself();
	void helpAndVersion();
	void badArgumentsFail();

private:
	QProcessEnvironment environment() const;
	bool prepare(StartupCase& c, Route route) const;
	bool configure(QProcess& child, const StartupCase& c, Child kind) const;
	Run runGui(const QStringList& arguments, StartupCase* c = nullptr) const;
	// Starts a ref-server of our own and waits until it has announced itself.
	std::optional<proto::InstanceInfo> startServer(QProcess& server, StartupCase& c) const;

	QTemporaryDir m_directory;
	QString m_root;
	QString m_work;
};

void TestAppSmoke::initTestCase()
{
	QVERIFY(m_directory.isValid());
#ifdef Q_OS_WIN
	restrictFixtureRoot(m_directory.path());
	QVERIFY(!QTest::currentTestFailed());
#endif
	m_work = QDir(m_directory.path()).filePath(u"work"_s);
	QVERIFY(QDir().mkpath(m_work));
	QVERIFY(QFileInfo(QStringLiteral(REF_SERVER_BINARY)).isExecutable());
	QVERIFY(QFileInfo(QStringLiteral(REF_GUI_BINARY)).isExecutable());

	QVERIFY(cleanEnvironment(QProcessEnvironment::systemEnvironment()));
	QVERIFY(!qEnvironmentVariableIsSet("QT_LOGGING_RULES"));
	QVERIFY(QFileInfo(QStringLiteral(REF_SERVER_BINARY)).isAbsolute());
	QVERIFY(QFileInfo(QStringLiteral(REF_GUI_BINARY)).isAbsolute());
	// Reserve only the lookup path used by the original auto-exit assertion.
	m_root = QFileInfo(m_directory.path()).canonicalFilePath();
	QVERIFY(!m_root.isEmpty() && privateDir(m_root));
	QVERIFY(qputenv("REF_STATE_DIR", (m_root + u"/auto/state"_s).toLocal8Bit()));
	QVERIFY(qputenv("REF_DATA_DIR", (m_root + u"/auto/data"_s).toLocal8Bit()));
	QVERIFY(client::instancesDirectory() == m_root + u"/auto/state/instances"_s);
	QVERIFY(qEnvironmentVariable("REF_DATA_DIR") == m_root + u"/auto/data"_s);
}

QProcessEnvironment TestAppSmoke::environment() const
{
	QProcessEnvironment env = QProcessEnvironment::systemEnvironment();
	env.insert(u"REF_STATE_DIR"_s, QDir(m_directory.path()).filePath(u"state"_s));
	env.insert(u"REF_DATA_DIR"_s, QDir(m_directory.path()).filePath(u"data"_s));
	env.insert(u"QT_QPA_PLATFORM"_s, u"offscreen"_s);
	// The program looks for a desktop notification service on the session bus. A test must never reach the
	// bus of the user's desktop, where a notification would really show: this address leads nowhere.
	env.insert(u"DBUS_SESSION_BUS_ADDRESS"_s, u"unix:path="_s + QDir(m_directory.path()).filePath(u"no-bus"_s));
	// The offscreen platform's theme asks for the families "Sans Serif" and "monospace", which macOS does not have; Qt
	// then warns that building the alias table took long. A real desktop platform does not ask for them. Anything else
	// on stderr still fails the test.
	env.insert(u"QT_LOGGING_RULES"_s, u"qt.qpa.fonts.warning=false"_s);
	// ref-gui finds ref-server on PATH when it is not next to it.
	const QString serverDirectory = QFileInfo(QStringLiteral(REF_SERVER_BINARY)).absolutePath();
	env.insert(u"PATH"_s, serverDirectory + QDir::listSeparator() + env.value(u"PATH"_s));
	return env;
}

bool TestAppSmoke::prepare(StartupCase& c, Route route) const
{
	c.route = route;
	const QDir parent(m_root);
	const QString name = route == Route::Auto ? u"auto"_s : route == Route::DirectReady ? u"direct-ready"_s : u"direct-unknown"_s;
	c.root = parent.filePath(name);
	if(QFileInfo(m_directory.path()).canonicalFilePath() != m_root || !privateDir(m_root) || !parent.mkdir(name) || !privateDir(c.root))
	{
		return false;
	}
	c.work = c.root + u"/work"_s;
	c.state = c.root + u"/state"_s;
	c.data = c.root + u"/data"_s;
	c.config = c.root + u"/config"_s;
	c.tmp = c.root + u"/tmp"_s;
	c.instances = c.state + u"/instances"_s;
	const QDir dir(c.root);
	for(const auto& path : {c.work, c.state, c.data, c.config, c.tmp})
	{
		if(!dir.mkdir(path) || !privateDir(path) || !QDir(path).entryList(Entries).isEmpty())
		{
			return false;
		}
	}
	if(route == Route::Auto)
	{
		const QFileInfo server(QStringLiteral(REF_SERVER_BINARY));
#ifdef Q_OS_WIN
		const QString fileName = u"ref-server.exe"_s;
#else
		const QString fileName = u"ref-server"_s;
#endif
		const QFileInfo sibling(QFileInfo(QStringLiteral(REF_GUI_BINARY)).dir(), fileName);
		if(client::instancesDirectory() != c.instances || server.fileName() != fileName || (sibling.exists() && sibling != server))
		{
			return false;
		}
	}
	return dir.entryList(Entries).size() == 5 && c.listen();
}

bool TestAppSmoke::configure(QProcess& child, const StartupCase& c, Child kind) const
{
	QProcessEnvironment env = environment();
	if((kind == Child::AutoGui) != (c.route == Route::Auto) || !cleanEnvironment(env) || !c.listener.isListening()
	   || c.fault != Fault::None || !privateDir(c.root) || !privateDir(c.work) || !privateDir(c.state) || !privateDir(c.data)
	   || !privateDir(c.config) || !privateDir(c.tmp))
	{
		return false;
	}
	// The server verifies native DOS paths component by component when opening the restore slot.
	env.insert(u"REF_STATE_DIR"_s, QDir::toNativeSeparators(c.state));
	env.insert(u"REF_DATA_DIR"_s, QDir::toNativeSeparators(c.data));
	env.insert(u"XDG_CONFIG_HOME"_s, QDir::toNativeSeparators(c.config));
	env.insert(u"TMPDIR"_s, QDir::toNativeSeparators(c.tmp));
	env.insert(u"TEMP"_s, QDir::toNativeSeparators(c.tmp));
	env.insert(u"TMP"_s, QDir::toNativeSeparators(c.tmp));
	if(kind != Child::ExplicitGui)
	{
		if(!QDir(c.state).entryList(Entries).isEmpty() || !QDir(c.data).entryList(Entries).isEmpty() || !QDir(c.config).entryList(Entries).isEmpty()
		   || !QDir(c.tmp).entryList(Entries).isEmpty() || !QDir(c.work).entryList(Entries).isEmpty())
		{
			return false;
		}
		env.insert(u"REF_UPDATE_API_BASE"_s, u"http://127.0.0.1:%1"_s.arg(c.listener.serverPort()));
	}
	else if(!c.proved || !c.sameServer())
	{
		return false;
	}
	child.setWorkingDirectory(c.work);
	child.setProcessEnvironment(env);
	return true;
}

Run TestAppSmoke::runGui(const QStringList& arguments, StartupCase* c) const
{
	Run run;
	QProcess gui;
	const bool automatic = c && c->route == Route::Auto;
	if(c && ((automatic && arguments != QStringList{u"--smoke"_s, c->work}) || (!automatic && !arguments.contains(u"--server"_s))
	         || !configure(gui, *c, automatic ? Child::AutoGui : Child::ExplicitGui)))
	{
		c->fail(Fault::Scope);
		QTest::qFail("GUI scope", __FILE__, __LINE__);
		return run;
	}
	if(!c)
	{
		const auto env = environment();
		if(!cleanEnvironment(env))
		{
			QTest::qFail("GUI environment", __FILE__, __LINE__);
			return run;
		}
		gui.setProcessEnvironment(env);
	}
	watch(gui, run, c);
	const QDeadlineTimer until(ProgramTimeoutMs, Qt::PreciseTimer);
	if(automatic)
	{
		c->deadline = QDeadlineTimer(ServerStartTimeoutMs, Qt::PreciseTimer);
		c->launch = QDateTime::currentMSecsSinceEpoch();
		c->floor = birthFloor();
	}
	gui.start(QStringLiteral(REF_GUI_BINARY), arguments);
	if(automatic && !c->awaitProof(gui))
	{
		c->fail(Fault::Status);
	}
	const bool completed = c ? c->pump(until, [&] { return gui.state() == QProcess::NotRunning; })
	                         : gui.waitForFinished(static_cast<int>(until.remainingTime()));
	const bool finished = completed && run.finished && !until.hasExpired();
	if(!finished && gui.state() != QProcess::NotRunning)
	{
		gui.kill(); // our own child
		gui.waitForFinished(ServerExitTimeoutMs);
	}
	run.finished = finished;
	run.drain(gui);
	run.exitCode = gui.exitCode();
	run.out = QString::fromUtf8(run.stdoutBytes);
	run.out.replace(u"\r\n"_s, u"\n"_s);
	run.err = QString::fromUtf8(run.stderrBytes);
	run.err.replace(u"\r\n"_s, u"\n"_s);
	if(!expectedGui(run, arguments) || (c && c->fault != Fault::None))
	{
		if(c)
		{
			c->fail(Fault::Stream);
		}
		QTest::qFail("GUI startup, exit or streams", __FILE__, __LINE__);
	}
	return run;
}

std::optional<proto::InstanceInfo> TestAppSmoke::startServer(QProcess& server, StartupCase& c) const
{
	if(!configure(server, c, Child::DirectServer))
	{
		c.fail(Fault::Scope);
		return std::nullopt;
	}
	watch(server, c.serverRun, &c);
	server.setProgram(QStringLiteral(REF_SERVER_BINARY));
	server.setArguments({u"--port"_s, u"0"_s, u"--token"_s, u"smoke-token"_s});
	c.deadline = QDeadlineTimer(ServerStartTimeoutMs, Qt::PreciseTimer);
	c.launch = QDateTime::currentMSecsSinceEpoch();
	c.floor = birthFloor();
	server.start();
	if(!c.awaitProof(server) || !c.serverRun.started || !c.instance || c.instance->pid != server.processId())
	{
		return std::nullopt;
	}
	return c.instance;
}

void TestAppSmoke::mockBackendStartsReadyWithoutAutoSession()
{
	const Run run = runGui({u"--mock"_s, u"--smoke"_s, m_work});

	QVERIFY2(run.finished, "timed out");
	QVERIFY2(run.exitCode == 0, qPrintable(u"exitCode=%1\nstderr:\n%2"_s.arg(run.exitCode).arg(run.err)));
	QCOMPARE(run.out, u"ready\n"_s);
	QVERIFY2(run.err.isEmpty(), qPrintable(run.err)); // no QML warnings either
}

void TestAppSmoke::explicitServerSupportsReadyContinueAndAttach()
{
	StartupCase c;
	QVERIFY(m_directory.autoRemove());
	m_directory.setAutoRemove(false);
	auto cleanup = qScopeGuard([&] { c.release(); });
	QVERIFY(prepare(c, Route::DirectReady));
	QProcess server;
	auto guard = qScopeGuard([&] {
		if(server.state() != QProcess::NotRunning)
		{
			stopServer(server, c);
		}
	});
	const std::optional<proto::InstanceInfo> instance = startServer(server, c);
	QVERIFY(instance);
	QVERIFY(c.proved);

	const QString url = u"ws://127.0.0.1:%1"_s.arg(instance->port);
	const Run ready = runGui({u"--server"_s, url, u"--token"_s, u"smoke-token"_s, u"--smoke"_s, c.work}, &c);
	QVERIFY2(ready.finished, "timed out");
	QVERIFY2(ready.exitCode == 0, qPrintable(u"exitCode=%1\nstderr:\n%2"_s.arg(ready.exitCode).arg(ready.err)));
	QCOMPARE(ready.out, u"ready\n"_s);
	QVERIFY2(ready.err.isEmpty(), qPrintable(ready.err));

	// -c starts a session when the directory has none yet.
	const Run continued = runGui({u"--server"_s, url, u"--token"_s, u"smoke-token"_s, u"-c"_s, u"--smoke"_s, c.work}, &c);
	QVERIFY2(continued.finished, "timed out");
	QVERIFY2(continued.exitCode == 0, qPrintable(u"exitCode=%1\nstderr:\n%2"_s.arg(continued.exitCode).arg(continued.err)));
	QVERIFY2(continued.out.startsWith(u"attached ses_"_s), qPrintable(continued.out));
	QVERIFY2(continued.err.isEmpty(), qPrintable(continued.err));
	const QString sessionId = continued.out.mid(u"attached "_s.size()).trimmed();
	QVERIFY(!sessionId.isEmpty());

	// -s attaches to that exact session.
	const Run attached = runGui({u"--server"_s, url, u"--token"_s, u"smoke-token"_s, u"-s"_s, sessionId, u"--smoke"_s, c.work}, &c);
	QVERIFY2(attached.finished, "timed out");
	QVERIFY2(attached.exitCode == 0, qPrintable(u"exitCode=%1\nstderr:\n%2"_s.arg(attached.exitCode).arg(attached.err)));
	QCOMPARE(attached.out, u"attached %1\n"_s.arg(sessionId));
	QVERIFY2(attached.err.isEmpty(), qPrintable(attached.err));

	// A wrong token never gets in; the program says so instead of waiting for ever.
	const Run refused = runGui({u"--server"_s, url, u"--token"_s, u"wrong"_s, u"--smoke"_s, c.work}, &c);
	QVERIFY2(refused.finished, "timed out");
	QCOMPARE(refused.exitCode, 1);
	QVERIFY2(!refused.err.isEmpty(), "says nothing");

	QVERIFY(stopServer(server, c));
	guard.dismiss();
	QVERIFY(c.finish());
	cleanup.dismiss();
	m_directory.setAutoRemove(true);
}
void TestAppSmoke::explicitServerRejectsUnknownSession()
{
	StartupCase c;
	QVERIFY(m_directory.autoRemove());
	m_directory.setAutoRemove(false);
	auto cleanup = qScopeGuard([&] { c.release(); });
	QVERIFY(prepare(c, Route::DirectUnknown));
	QProcess server;
	auto guard = qScopeGuard([&] {
		if(server.state() != QProcess::NotRunning)
		{
			stopServer(server, c);
		}
	});
	const std::optional<proto::InstanceInfo> instance = startServer(server, c);
	QVERIFY(instance);
	QVERIFY(c.proved);

	const Run run = runGui({u"--server"_s,
	                        u"ws://127.0.0.1:%1"_s.arg(instance->port),
	                        u"--token"_s,
	                        u"smoke-token"_s,
	                        u"-s"_s,
	                        u"ses_does_not_exist"_s,
	                        u"--smoke"_s,
	                        c.work}, &c);

	QVERIFY2(run.finished, "timed out");
	QCOMPARE(run.exitCode, 1);
	QCOMPARE(run.err, MissingSession);
	QVERIFY(!run.err.contains(u"ses_does_not_exist"_s));

	QVERIFY(stopServer(server, c));
	guard.dismiss();
	QVERIFY(c.finish());
	cleanup.dismiss();
	m_directory.setAutoRemove(true);
}

// No --server: ref-gui starts a backend of its own, which leaves again with its last client.
void TestAppSmoke::startsTheBackendItself()
{
	StartupCase c;
	QVERIFY(m_directory.autoRemove());
	m_directory.setAutoRemove(false);
	auto cleanup = qScopeGuard([&] { c.release(); });
	QVERIFY(prepare(c, Route::Auto));
	const Run run = runGui({u"--smoke"_s, c.work}, &c);
	const QDeadlineTimer until(ServerExitTimeoutMs, Qt::PreciseTimer);

	QVERIFY2(run.finished, "timed out");
	QVERIFY2(run.exitCode == 0, qPrintable(u"exitCode=%1\nstderr:\n%2"_s.arg(run.exitCode).arg(run.err)));
	QCOMPARE(run.out, u"ready\n"_s);
	QVERIFY(c.proved);
	QVERIFY(c.awaitAutoExit(until));
	QVERIFY(c.fault == Fault::None && !until.hasExpired());
	QTRY_VERIFY_WITH_TIMEOUT(client::liveInstances(client::instancesDirectory()).isEmpty(), ServerExitTimeoutMs);
	QVERIFY(c.fault == Fault::None && !until.hasExpired());
	QVERIFY(c.autoGone());
	QVERIFY(c.fault == Fault::None && !until.hasExpired());
	c.exited = true;
	QVERIFY(c.finish());
	cleanup.dismiss();
	m_directory.setAutoRemove(true);
}

void TestAppSmoke::helpAndVersion()
{
	const Run help = runGui({u"--help"_s});
	QVERIFY2(help.exitCode == 0, qPrintable(u"exitCode=%1\nstderr:\n%2"_s.arg(help.exitCode).arg(help.err)));
	QVERIFY(help.out.contains(u"--server"_s));

	const Run version = runGui({u"-V"_s});
	QVERIFY2(version.exitCode == 0, qPrintable(u"exitCode=%1\nstderr:\n%2"_s.arg(version.exitCode).arg(version.err)));
	QVERIFY(version.out.startsWith(u"ref-gui "_s));
}

void TestAppSmoke::badArgumentsFail()
{
	const Run missing = runGui({u"/this/does/not/exist"_s});
	QCOMPARE(missing.exitCode, 2);
	QVERIFY(missing.err.contains(u"not a directory"_s));

	const Run model = runGui({u"--model"_s, u"nonsense"_s});
	QCOMPARE(model.exitCode, 2);
}

QTEST_GUILESS_MAIN(TestAppSmoke)
#include "tst_app_smoke.moc"
