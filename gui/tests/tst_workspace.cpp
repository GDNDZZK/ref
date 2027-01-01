#include "app/workspace.h"
#include "coro_test.h"
#include "fake_backend.h"

#include <QJSEngine>
#include <QJsonArray>
#include <QJsonValue>
#include <QSignalSpy>
#include <QTemporaryDir>
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QJsonDocument>
#include <QScopeGuard>
#include <QSet>
#include <QtTest>

#include <algorithm>
#include <functional>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;
using namespace refgui;
using namespace refgui::test;
using refgui::client::Backend;

namespace
{

constexpr int ReconnectTimeoutMs = 8000; // the backend retries after a second

constexpr int settleMs = 100; // time for the messages in flight to be handled
constexpr int QuietMs = 200;  // long enough for a request that should not go out to show

// The requests the server answers only for a live session; attach loads one that is not.
bool needsLiveSession(const QString& op)
{
	static const QSet<QString> ops{u"prompt"_s,          u"abort"_s,         u"remove_queued"_s, u"shell"_s,        u"question_reply"_s,
		                          u"permission_reply"_s, u"retry_now"_s,     u"run_tool_now"_s,  u"get_image"_s,    u"messages"_s,
		                          u"set_model"_s,        u"set_agent"_s,     u"set_variant"_s,   u"rename"_s,       u"set_title"_s,
		                          u"set_goal"_s,         u"set_cwd"_s,       u"compact"_s,       u"peer_command"_s, u"close"_s};
	return ops.contains(op);
}

// A backend with a few sessions that answers like the real one for what the workspace asks.
class StubServer
{
public:
	explicit StubServer(FakeBackend& fake)
		: m_fake(fake)
	{
		fake.onRequest = [this](const QJsonObject& request) { answer(request); };
		fake.onHello = [this](const QJsonObject& hello) {
			for(const QString& id : std::as_const(m_foregroundIds))
			{
				if(m_sessions.contains(id))
				{
					m_sessions[id][u"attached"_s] = std::max(0, m_sessions[id].value(u"attached"_s).toInt() - 1);
				}
			}
			m_foregroundIds.clear();
			QJsonObject result{{u"server_version"_s, FakeServerVersion}, {u"protocol"_s, m_protocol}};
			if(m_readonly)
			{
				result.insert(u"readonly"_s, true);
			}
			if(m_restoreOffer)
			{
				result.insert(u"restore_offer"_s, *m_restoreOffer);
			}
			m_fake.respond(hello, result);
		};
	}

	void add(const QString& id, qint64 created, const QString& cwd = u"/work"_s, const std::optional<QString>& parent = std::nullopt)
	{
		m_sessions.insert(id, sessionInfoJson(id, {.title = u"Title "_s + id, .cwd = cwd, .createdAt = created, .parent = parent}));
	}
	void addHistory(const QString& id, qint64 created, const QString& cwd = u"/work"_s, const std::optional<QString>& parent = std::nullopt)
	{
		m_sessions.insert(id, sessionInfoJson(id, {.title = u"Title "_s + id, .cwd = cwd, .createdAt = created, .live = false, .parent = parent}));
	}
	void setName(const QString& id, const QString& name) { m_sessions[id][u"name"_s] = name; }
	void setAttached(const QString& id, int count) { m_sessions[id][u"attached"_s] = count; }
	void setState(const QString& id, const QString& state)
	{
		m_sessions[id][u"status"_s] = QJsonObject{{u"state"_s, state}};
		broadcast();
	}
	void setProtocol(int protocol) { m_protocol = protocol; }
	void setReadOnly(bool readonly) { m_readonly = readonly; }
	// What Hello offers for restore (RestoreOffer.sessions as {info, interrupted} objects), and the
	// session a front end had in front. The stub answers answer_restore like the server: the live
	// sessions come back first, then the frame that ends the offer, then the response.
	void offerRestore(const QJsonArray& sessions, const QString& viewed = {})
	{
		QJsonObject offer{{u"sessions"_s, sessions}};
		if(!viewed.isEmpty())
		{
			offer.insert(u"viewed"_s, viewed);
		}
		m_restoreOffer = offer;
	}
	// One offered session, as the offer lists it.
	QJsonObject candidate(const QString& id, bool interrupted) const
	{
		return {{u"info"_s, m_sessions.value(id)}, {u"interrupted"_s, interrupted}};
	}
	// A session goes back to history, as after a backend restart.
	void setNotLive(const QString& id) { m_sessions[id][u"live"_s] = false; }
	void setLive(const QString& id) { m_sessions[id][u"live"_s] = true; }
	// Like the server when any session goes live: the offer ends at once for every front end; the
	// list of live sessions follows (broadcast) a moment later.
	void dismissOffer()
	{
		if(!m_restoreOffer)
		{
			return;
		}
		m_restoreOffer.reset();
		m_fake.send({{u"kind"_s, u"restore_offer"_s}, {u"offer"_s, QJsonValue::Null}, {u"restored_ids"_s, QJsonArray{}}});
	}
	// Another front end answered the offer while no window was connected: the next Hello has none.
	void forgetOffer() { m_restoreOffer.reset(); }

	// The to-do list the session's info carries.
	void setTodos(const QString& id, const QJsonArray& todos) { m_sessions[id][u"todos"_s] = todos; }

	// The messages an attach brings for the session.
	void setMessages(const QString& id, const QJsonArray& messages) { m_messages.insert(id, messages); }

	// The questions an attach brings for the session (pending_questions).
	void setQuestions(const QString& id, const QJsonArray& questions) { m_questions.insert(id, questions); }

	// While held, a question reply is recorded but not answered.
	void holdQuestionReply(bool hold) { m_holdQuestionReply = hold; }

	// Answers the oldest held question reply (refused when failQuestionReply is set).
	void releaseQuestionReply()
	{
		Q_ASSERT(!m_heldQuestionReplies.isEmpty());
		const QJsonObject request = m_heldQuestionReplies.takeFirst();
		if(m_questionError.isEmpty())
		{
			m_fake.respond(request, {});
		}
		else
		{
			m_fake.fail(request, m_questionError);
		}
	}

	// While set, a question reply is refused with this text and optional code.
	void failQuestionReply(const QString& error, const QString& code = {}) { m_questionError = error; m_questionCode = code; }
	void failPermissionReply(const QString& error, const QString& code = {}) { m_permissionError = error; m_permissionCode = code; }
	void failListDirs(const QString& error, const QString& code = {}) { m_listDirsError = error; m_listDirsCode = code; }

	void failAttach(const QString& sessionId, const QString& error) { m_failAttachId = sessionId; m_failAttachError = error; }
	// The base64 text get_image answers with.
	void setImageData(const QString& data) { m_imageData = data; }

	// How the stub answers shutdown: with this error, or by closing the connection.
	void failShutdown(const QString& error) { m_shutdownError = error; }
	void closeOnShutdown() { m_closeOnShutdown = true; }
	void setModels(const QJsonArray& models) { m_models = models; }
	void setConfigWarnings(const QJsonArray& warnings) { m_configWarnings = warnings; }

	// While held, a detach is recorded but neither carried out nor answered.
	void holdDetach(bool hold) { m_holdDetach = hold; }

	// While held, watch_all is recorded and left unanswered.
	void holdWatchAll(bool hold) { m_holdWatchAll = hold; }

	void releaseDetach()
	{
		m_holdDetach = false;
		const std::optional<QJsonObject> held = std::exchange(m_heldDetach, std::nullopt);
		if(held)
		{
			answer(*held);
		}
	}

	void holdAttach(bool hold) { m_holdAttach = hold; }
	qsizetype heldAttachCount() const { return m_heldAttaches.size(); }
	void releaseNextAttach()
	{
		Q_ASSERT(!m_heldAttaches.isEmpty());
		respondAttach(m_heldAttaches.takeFirst());
	}
	void releaseAttachAt(qsizetype index)
	{
		Q_ASSERT(index >= 0 && index < m_heldAttaches.size());
		respondAttach(m_heldAttaches.takeAt(index));
	}
	void failHeldAttachAt(qsizetype index, const QString& error)
	{
		Q_ASSERT(index >= 0 && index < m_heldAttaches.size());
		m_fake.fail(m_heldAttaches.takeAt(index), error);
	}

	QStringList ops() const
	{
		QStringList result;
		for(const QJsonObject& request : m_fake.requests())
		{
			result.append(request.value(u"op"_s).toString());
		}
		return result;
	}

	// The requests of one kind.
	QList<QJsonObject> requests(const QString& op) const
	{
		QList<QJsonObject> result;
		for(const QJsonObject& request : m_fake.requests())
		{
			if(request.value(u"op"_s).toString() == op)
			{
				result.append(request);
			}
		}
		return result;
	}

	void broadcast() { m_fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, list()}}); }

	QJsonObject info(const QString& id) const { return m_sessions.value(id); }

	void remove(const QString& id)
	{
		m_foregroundIds.remove(id);
		m_sessions.remove(id);
		broadcast();
	}

	void setUpdateStatus(const QJsonObject& status) { m_updateStatus = status; }
	void setCheckUpdateStatus(const QJsonObject& status) { m_checkUpdateStatus = status; }
	void setCheckUpdateCatalog(const std::optional<QJsonObject>& catalog) { m_checkUpdateCatalog = catalog; }
	void holdCheckUpdate(bool hold) { m_holdCheckUpdate = hold; }
	QList<QJsonObject> heldCheckUpdates() const { return m_heldCheckUpdates; }
	void clearHeldCheckUpdates() { m_heldCheckUpdates.clear(); }
	void respondCheckUpdate(const QJsonObject& request)
	{
		if(!m_checkUpdateStatus.isEmpty())
		{
			m_updateStatus = m_checkUpdateStatus;
		}
		QJsonObject payload{{u"status"_s, currentUpdateStatus()}};
		if(m_checkUpdateCatalog.has_value())
		{
			payload.insert(u"catalog"_s, *m_checkUpdateCatalog);
		}
		m_fake.respond(request, payload);
	}
	void setReleasesPage(int page, const QJsonObject& payload) { m_releasesPages.insert(page, payload); }
	void setDefaultReleasesIncludePrerelease(bool enabled) { m_defaultReleasesIncludePrerelease = enabled; }
	void setReleasesCatalog(const QJsonArray& releases) { m_releasesCatalog = releases; m_hasReleasesCatalog = true; }
	void setReleaseNotes(const QString& tag, const QJsonObject& summary) { m_releaseNotes.insert(tag, summary); }
	void setReleaseNotesError(const QString& tag, const QString& error) { m_releaseNotesErrors.insert(tag, error); }
	void holdReleaseNotes(bool hold) { m_holdReleaseNotes = hold; }
	QList<QJsonObject> heldReleaseNotes() const { return m_heldReleaseNotes; }
	void clearHeldReleaseNotes() { m_heldReleaseNotes.clear(); }
	void respondReleaseNotes(const QJsonObject& request)
	{
		const QString tag = request.value(u"tag"_s).toString();
		const QString err = m_releaseNotesErrors.value(tag);
		if(!err.isEmpty())
		{
			m_fake.fail(request, err);
			return;
		}
		if(m_releaseNotes.contains(tag))
		{
			m_fake.respond(request, m_releaseNotes.value(tag));
			return;
		}
		m_fake.fail(request, u"release not found: %1"_s.arg(tag));
	}
	void pushUpdateStatus(const QJsonObject& status) { m_fake.send({{u"kind"_s, u"update_status"_s}, {u"status"_s, status}}); }
	void pushUpdateApplying(const QString& fromVersion, const QString& toVersion, bool relaunch)
	{
		m_fake.send({{u"kind"_s, u"update_applying"_s},
		             {u"from_version"_s, fromVersion},
		             {u"to_version"_s, toVersion},
		             {u"relaunch"_s, relaunch}});
	}
	void pushGroups(const QJsonArray& groups)
	{
		m_groups = groups;
		m_fake.send({{u"kind"_s, u"groups_changed"_s}, {u"groups"_s, m_groups}});
	}
	void pushHistoryChanged() { m_fake.send({{u"kind"_s, u"history_changed"_s}}); }
	void setSessionPinnedAt(const QString& id, qint64 pinnedAt) { m_sessions[id][u"pinned_at"_s] = pinnedAt; }
	void holdRestoreGroupMember(bool hold) { m_holdRestoreGroupMember = hold; }
	void setRestoreGroupMemberError(const QString& error) { m_restoreGroupMemberError = error; }
	void releaseRestoreGroupMember()
	{
		const QList<QJsonObject> held = std::exchange(m_heldRestoreGroupMembers, {});
		for(const QJsonObject& req : held)
		{
			respondRestoreGroupMember(req);
		}
	}
	void addExtraResolved(const QString& query, std::optional<QString> sessionId) { m_extraResolved.insert(query, std::move(sessionId)); }
	void clearExtraResolved() { m_extraResolved.clear(); }
	void failResolveSessions(const QString& error, const QString& code = {}) { m_resolveError = error; m_resolveCode = code; }
	QJsonArray list() const
	{
		QJsonArray array;
		for(const QJsonObject& info : m_sessions)
		{
			if(info.value(u"live"_s).toBool(true))
			{
				array.append(info);
			}
		}
		return array;
	}

	void answer(const QJsonObject& request)
	{
		const QString op = request.value(u"op"_s).toString();
		const QString id = request.value(u"session_id"_s).toString();
		if(needsLiveSession(op) && m_sessions.contains(id) && !m_sessions.value(id).value(u"live"_s).toBool(true))
		{
			m_fake.fail(request, u"Session %1 is not live (attach to it first)."_s.arg(id));
			return;
		}
		if(op == u"create_session"_s)
		{
			const QString created = u"ses_new%1"_s.arg(++m_created);
			QJsonObject info = sessionInfoJson(created, {.title = u"Title "_s + created, .cwd = request.value(u"cwd"_s).toString(), .createdAt = 100 + m_created});
			if(request.contains(u"agent"_s) && request.value(u"agent"_s).isString())
			{
				info[u"agent"_s] = request.value(u"agent"_s).toString();
			}
			m_sessions.insert(created, info);
			dismissOffer();
			m_fake.respond(request, {{u"session"_s, info}});
			broadcast();
		}
		else if(op == u"attach"_s)
		{
			if(id == m_failAttachId && !m_failAttachError.isEmpty())
			{
				m_fake.fail(request, m_failAttachError);
				return;
			}
			if(!m_sessions.contains(id))
			{
				m_fake.fail(request, u"no such session"_s);
				return;
			}
			if(m_holdAttach)
			{
				m_heldAttaches.append(request);
				return;
			}
			respondAttach(request);
		}
		else if(op == u"detach"_s)
		{
			if(m_holdDetach)
			{
				m_heldDetach = request;
				return;
			}
			const bool wasForeground = m_foregroundIds.remove(id);
			if(wasForeground && m_sessions.contains(id))
			{
				m_sessions[id][u"attached"_s] = std::max(0, m_sessions[id].value(u"attached"_s).toInt() - 1);
			}
			m_fake.respond(request, {});
			if(wasForeground)
			{
				broadcast();
			}
		}
		else if(op == u"close"_s)
		{
			m_fake.respond(request, {});
			remove(id);
		}
		else if(op == u"rename"_s)
		{
			const QString name = request.value(u"name"_s).toString();
			if(name == u"taken"_s)
			{
				m_fake.fail(request, u"That name is taken."_s);
				return;
			}
			m_sessions[id][u"name"_s] = name;
			m_fake.respond(request, {{u"session"_s, m_sessions.value(id)}});
			broadcast();
		}
		else if(op == u"set_title"_s)
		{
			const QString title = request.value(u"title"_s).toString();
			if(title == u"taken"_s)
			{
				m_fake.fail(request, u"Invalid title."_s);
				return;
			}
			m_sessions[id][u"title"_s] = title;
			m_fake.respond(request, {{u"session"_s, m_sessions.value(id)}});
			broadcast();
		}
		else if(op == u"set_goal"_s)
		{
			if(request.contains(u"goal"_s) && request.value(u"goal"_s).isObject())
			{
				m_sessions[id][u"goal"_s] = request.value(u"goal"_s).toObject();
			}
			else
			{
				m_sessions[id].remove(u"goal"_s);
			}
			m_fake.respond(request, {{u"session"_s, m_sessions.value(id)}});
			broadcast();
		}
		else if(op == u"prompt"_s)
		{
			m_fake.respond(request, {{u"queued"_s, false}, {u"message_id"_s, u"u2"_s}});
		}
		else if(op == u"peer_command"_s)
		{
			m_fake.respond(request, {{u"text"_s, u"Peer: "_s + request.value(u"args"_s).toString()}});
		}
		else if(op == u"set_pinned"_s)
		{
			if(!m_sessions.contains(id))
			{
				m_fake.fail(request, u"Session not found"_s);
				return;
			}
			if(request.value(u"pinned"_s).toBool())
			{
				m_sessions[id].insert(u"pinned_at"_s, 1000 + ++m_pinSeq);
			}
			else
			{
				m_sessions[id].remove(u"pinned_at"_s);
			}
			m_fake.respond(request, {{u"session"_s, m_sessions.value(id)}});
			if(m_sessions.value(id).value(u"live"_s).toBool(true))
			{
				broadcast();
			}
			else
			{
				pushHistoryChanged();
			}
		}
		else if(op == u"watch_all"_s && m_holdWatchAll)
		{
			return;
		}
		else if(op == u"list_history"_s)
		{
			const QString cwdFilter = request.value(u"cwd"_s).toString();
			const QString creatorFilter = request.value(u"creator"_s).toString();
			const QString queryFilter = request.value(u"query"_s).toString();
			const int limit = request.value(u"limit"_s).toInt(0);
			const int offset = std::max(0, request.value(u"offset"_s).toInt(0));
			const bool excludeLive = request.value(u"exclude_live"_s).toBool(false);
			QList<QJsonObject> matching;
			for(const QJsonObject& info : m_sessions)
			{
				if(excludeLive && info.value(u"live"_s).toBool(true))
				{
					continue;
				}
				if(!cwdFilter.isEmpty() && info.value(u"cwd"_s).toString() != cwdFilter)
				{
					continue;
				}
				const QString parent = info.value(u"parent"_s).toString();
				if(creatorFilter == u"user"_s && !parent.isEmpty())
				{
					continue;
				}
				if(!creatorFilter.isEmpty() && creatorFilter != u"user"_s && parent != creatorFilter)
				{
					continue;
				}
				if(!queryFilter.isEmpty())
				{
					const QString haystack = info.value(u"title"_s).toString() + u' ' + info.value(u"name"_s).toString()
					                         + u' ' + info.value(u"cwd"_s).toString() + u' ' + info.value(u"id"_s).toString();
					if(!haystack.contains(queryFilter, Qt::CaseInsensitive))
					{
						continue;
					}
				}
				matching.append(info);
			}
			std::ranges::sort(matching, [](const QJsonObject& a, const QJsonObject& b) {
				const bool aPinned = a.contains(u"pinned_at"_s);
				const bool bPinned = b.contains(u"pinned_at"_s);
				if(aPinned != bPinned)
				{
					return aPinned;
				}
				if(aPinned)
				{
					const qint64 ap = a.value(u"pinned_at"_s).toInteger();
					const qint64 bp = b.value(u"pinned_at"_s).toInteger();
					if(ap != bp)
					{
						return ap > bp;
					}
				}
				const qint64 au = a.value(u"updated_at"_s).toInteger(a.value(u"created_at"_s).toInteger());
				const qint64 bu = b.value(u"updated_at"_s).toInteger(b.value(u"created_at"_s).toInteger());
				if(au != bu)
				{
					return au > bu;
				}
				const qint64 ac = a.value(u"created_at"_s).toInteger();
				const qint64 bc = b.value(u"created_at"_s).toInteger();
				if(ac != bc)
				{
					return ac > bc;
				}
				return a.value(u"id"_s).toString() < b.value(u"id"_s).toString();
			});
			QJsonArray array;
			for(qsizetype i = offset; i < matching.size() && (limit <= 0 || array.size() < limit); ++i)
			{
				array.append(matching.at(i));
			}
			m_fake.respond(request, {{u"sessions"_s, array}, {u"total"_s, int(matching.size())}});
		}
		else if(op == u"list_sessions"_s || op == u"watch_all"_s)
		{
			m_fake.respond(request, {{u"sessions"_s, list()}});
		}
		else if(op == u"list_dirs"_s)
		{
			if(!m_listDirsError.isEmpty())
			{
				m_fake.fail(request, m_listDirsError, m_listDirsCode);
				return;
			}
			m_fake.respond(request, {{u"path"_s, u"/work"_s}, {u"dirs"_s, QJsonArray{u"a"_s, u"b"_s}}});
		}
		else if(op == u"get_config"_s)
		{
			m_fake.respond(request,
			               {{u"config"_s,
			                 QJsonObject{{u"default_agent"_s, u"build"_s},
			                             {u"agents"_s, QJsonArray{QJsonObject{{u"name"_s, u"build"_s}, {u"description"_s, u""_s}}, QJsonObject{{u"name"_s, u"plan"_s}, {u"description"_s, u""_s}}}},
			                             {u"models"_s, m_models},
			                             {u"warnings"_s, m_configWarnings}}}});
		}
		else if(op == u"reload_config"_s)
		{
			m_fake.send({{u"kind"_s, u"config_changed"_s}, {u"warnings"_s, m_configWarnings}});
			m_fake.respond(request,
			               {{u"config"_s,
			                 QJsonObject{{u"default_agent"_s, u"build"_s},
			                             {u"agents"_s, QJsonArray{QJsonObject{{u"name"_s, u"build"_s}, {u"description"_s, u""_s}}, QJsonObject{{u"name"_s, u"plan"_s}, {u"description"_s, u""_s}}}},
			                             {u"models"_s, m_models},
			                             {u"warnings"_s, m_configWarnings}}},
			                {u"mcp_servers"_s, QJsonArray()},
			                {u"warnings"_s, m_configWarnings}});
		}
		else if(op == u"get_config_files"_s)
		{
			const QJsonObject file{{u"file"_s, u"ref.json"_s},
			                       {u"active"_s, true},
			                       {u"exists"_s, true},
			                       {u"summary"_s, u""_s},
			                       {u"modified_at"_s, 0},
			                       {u"size"_s, 4}};
			m_fake.respond(request, {{u"config_dir"_s, u"/work/.ref"_s},
			                         {u"files"_s, QJsonArray{file}},
			                         {u"selected_file"_s, u"ref.json"_s},
			                         {u"raw_text"_s, u"{\n}\n"_s},
			                         {u"parsed"_s, QJsonObject()},
			                         {u"env_status"_s, QJsonObject()},
			                         {u"has_jsonc_override"_s, false}});
		}
		else if(op == u"mcp_status"_s)
		{
			m_fake.respond(request, {{u"servers"_s, QJsonArray()}});
		}
		else if(op == u"set_agent"_s)
		{
			m_sessions[id][u"agent"_s] = request.value(u"agent"_s);
			m_fake.respond(request, {{u"session"_s, m_sessions.value(id)}});
		}
		else if(op == u"set_model"_s)
		{
			m_sessions[id][u"model"_s] = request.value(u"model"_s).toObject();
			m_fake.respond(request, {{u"session"_s, m_sessions.value(id)}});
		}
		else if(op == u"set_variant"_s)
		{
			QJsonObject model = m_sessions[id].value(u"model"_s).toObject();
			const QString v = request.value(u"variant"_s).toString();
			if(v.isEmpty())
			{
				model.remove(u"variant"_s);
			}
			else
			{
				model.insert(u"variant"_s, v);
			}
			m_sessions[id][u"model"_s] = model;
			m_fake.respond(request, {{u"session"_s, m_sessions.value(id)}});
		}
		else if(op == u"undo"_s)
		{
			const QJsonObject image{{u"mime"_s, u"image/png"_s}, {u"data"_s, u"YWJj"_s}, {u"name"_s, u"shot.png"_s}};
			m_fake.respond(request, {{u"text"_s, u"take this back"_s}, {u"images"_s, QJsonArray{image}}});
		}
		else if(op == u"question_reply"_s && m_holdQuestionReply)
		{
			m_heldQuestionReplies.append(request);
		}
		else if(op == u"question_reply"_s && !m_questionError.isEmpty())
		{
			m_fake.fail(request, m_questionError, m_questionCode);
		}
		else if(op == u"permission_reply"_s && !m_permissionError.isEmpty())
		{
			m_fake.fail(request, m_permissionError, m_permissionCode);
		}
		else if(op == u"run_tool_now"_s)
		{
			m_fake.respond(request, {{u"ran"_s, true}});
		}
		else if(op == u"get_image"_s)
		{
			m_fake.respond(request, {{u"image"_s, QJsonObject{{u"mime"_s, u"image/png"_s}, {u"data"_s, m_imageData}}}});
		}
		else if(op == u"shutdown"_s && m_closeOnShutdown)
		{
			m_fake.socket()->close();
		}
		else if(op == u"shutdown"_s && !m_shutdownError.isEmpty())
		{
			m_fake.fail(request, m_shutdownError);
		}
		else if(op == u"shutdown"_s)
		{
			m_fake.respond(request, {});
		}
		else if(op == u"list_groups"_s)
		{
			m_fake.respond(request, {{u"groups"_s, m_groups}});
		}
		else if(op == u"stash_all"_s)
		{
			QJsonArray members;
			int pos = 0;
			for(auto it = m_sessions.begin(); it != m_sessions.end(); ++it)
			{
				if(!it->value(u"live"_s).toBool(true))
				{
					continue;
				}
				(*it)[u"live"_s] = false;
				(*it)[u"attached"_s] = 0;
				m_foregroundIds.remove(it.key());
				members.append(QJsonObject{{u"session_id"_s, it.key()}, {u"position"_s, pos++}, {u"info"_s, *it}});
			}
			if(members.isEmpty())
			{
				m_fake.respond(request, {{u"group"_s, QJsonValue::Null}, {u"groups"_s, m_groups}});
				return;
			}
			const QString gid = u"grp_%1"_s.arg(++m_groupSeq);
			const QString name = request.value(u"name"_s).toString().isEmpty() ? u"Stash %1"_s.arg(m_groupSeq) : request.value(u"name"_s).toString();
			const QJsonObject group{{u"id"_s, gid}, {u"name"_s, name}, {u"locked"_s, false}, {u"created_at"_s, 1000}, {u"updated_at"_s, 1000}, {u"members"_s, members}};
			m_groups.prepend(group);
			m_fake.respond(request, {{u"group"_s, group}, {u"groups"_s, m_groups}});
			broadcast();
		}
		else if(op == u"create_group"_s)
		{
			const QString gid = u"grp_%1"_s.arg(++m_groupSeq);
			const QString name = request.value(u"name"_s).toString().isEmpty() ? u"Group %1"_s.arg(m_groupSeq) : request.value(u"name"_s).toString();
			const bool stashLive = request.value(u"stash_live"_s).toBool(true);
			QJsonArray members;
			int pos = 0;
			const QJsonArray sids = request.value(u"session_ids"_s).toArray();
			for(const QJsonValue& val : sids)
			{
				const QString sid = val.toString();
				if(m_sessions.contains(sid))
				{
					if(stashLive)
					{
						m_sessions[sid][u"live"_s] = false;
						m_sessions[sid][u"attached"_s] = 0;
						m_foregroundIds.remove(sid);
					}
					members.append(QJsonObject{{u"session_id"_s, sid}, {u"position"_s, pos++}, {u"info"_s, m_sessions.value(sid)}});
				}
			}
			const QJsonObject group{{u"id"_s, gid}, {u"name"_s, name}, {u"locked"_s, false}, {u"created_at"_s, 1000}, {u"updated_at"_s, 1000}, {u"members"_s, members}};
			m_groups.prepend(group);
			m_fake.respond(request, {{u"group"_s, group}, {u"groups"_s, m_groups}});
			if(stashLive)
			{
				broadcast();
			}
		}
		else if(op == u"rename_group"_s)
		{
			const QString gid = request.value(u"group_id"_s).toString();
			const QString name = request.value(u"name"_s).toString();
			for(int i = 0; i < m_groups.size(); ++i)
			{
				QJsonObject g = m_groups.at(i).toObject();
				if(g.value(u"id"_s).toString() == gid)
				{
					g[u"name"_s] = name;
					m_groups[i] = g;
				}
			}
			m_fake.respond(request, {{u"groups"_s, m_groups}});
		}
		else if(op == u"set_group_locked"_s)
		{
			const QString gid = request.value(u"group_id"_s).toString();
			const bool locked = request.value(u"locked"_s).toBool();
			for(int i = 0; i < m_groups.size(); ++i)
			{
				QJsonObject g = m_groups.at(i).toObject();
				if(g.value(u"id"_s).toString() == gid)
				{
					g[u"locked"_s] = locked;
					m_groups[i] = g;
				}
			}
			m_fake.respond(request, {{u"groups"_s, m_groups}});
		}
		else if(op == u"delete_group"_s)
		{
			const QString gid = request.value(u"group_id"_s).toString();
			QJsonArray next;
			for(const QJsonValue& val : m_groups)
			{
				if(val.toObject().value(u"id"_s).toString() != gid)
				{
					next.append(val);
				}
			}
			m_groups = next;
			m_fake.respond(request, {{u"groups"_s, m_groups}});
		}
		else if(op == u"add_to_group"_s)
		{
			const QString gid = request.value(u"group_id"_s).toString();
			const QString sid = request.value(u"session_id"_s).toString();
			const bool stashLive = request.value(u"stash_live"_s).toBool(true);
			if(stashLive && m_sessions.contains(sid))
			{
				m_sessions[sid][u"live"_s] = false;
				m_sessions[sid][u"attached"_s] = 0;
				m_foregroundIds.remove(sid);
			}
			for(int i = 0; i < m_groups.size(); ++i)
			{
				QJsonObject g = m_groups.at(i).toObject();
				if(g.value(u"id"_s).toString() == gid)
				{
					QJsonArray members = g.value(u"members"_s).toArray();
					members.append(QJsonObject{{u"session_id"_s, sid}, {u"position"_s, int(members.size())}, {u"info"_s, m_sessions.value(sid)}});
					g[u"members"_s] = members;
					m_groups[i] = g;
				}
			}
			m_fake.respond(request, {{u"groups"_s, m_groups}});
			if(stashLive)
			{
				broadcast();
			}
		}
		else if(op == u"remove_from_group"_s)
		{
			const QString gid = request.value(u"group_id"_s).toString();
			const QString sid = request.value(u"session_id"_s).toString();
			for(int i = 0; i < m_groups.size(); ++i)
			{
				QJsonObject g = m_groups.at(i).toObject();
				if(g.value(u"id"_s).toString() == gid)
				{
					QJsonArray nextMembers;
					int pos = 0;
					for(const QJsonValue& mv : g.value(u"members"_s).toArray())
					{
						QJsonObject m = mv.toObject();
						if(m.value(u"session_id"_s).toString() != sid)
						{
							m[u"position"_s] = pos++;
							nextMembers.append(m);
						}
					}
					g[u"members"_s] = nextMembers;
					m_groups[i] = g;
				}
			}
			m_fake.respond(request, {{u"groups"_s, m_groups}});
		}
		else if(op == u"restore_group"_s)
		{
			const QString gid = request.value(u"group_id"_s).toString();
			QJsonArray restoredIds;
			for(int i = 0; i < m_groups.size(); ++i)
			{
				QJsonObject g = m_groups.at(i).toObject();
				if(g.value(u"id"_s).toString() == gid)
				{
					QJsonArray members = g.value(u"members"_s).toArray();
					for(int j = 0; j < members.size(); ++j)
					{
						QJsonObject m = members.at(j).toObject();
						const QString sid = m.value(u"session_id"_s).toString();
						if(m_sessions.contains(sid) && !m_sessions[sid].value(u"live"_s).toBool(true))
						{
							m_sessions[sid][u"live"_s] = true;
							restoredIds.append(sid);
						}
						m[u"info"_s] = m_sessions.value(sid);
						members[j] = m;
					}
					g[u"members"_s] = members;
					m_groups[i] = g;
				}
			}
			m_fake.respond(request, {{u"restored_ids"_s, restoredIds}, {u"groups"_s, m_groups}});
			broadcast();
		}
		else if(op == u"restore_group_member"_s)
		{
			if(m_holdRestoreGroupMember)
			{
				m_heldRestoreGroupMembers.append(request);
				return;
			}
			respondRestoreGroupMember(request);
		}
		else if(op == u"resolve_sessions"_s)
		{
			if(!m_resolveError.isEmpty())
			{
				m_fake.fail(request, m_resolveError, m_resolveCode);
				return;
			}
			QJsonObject resolved;
			for(const QJsonValue& val : request.value(u"queries"_s).toArray())
			{
				const QString query = val.toString().trimmed();
				if(query.isEmpty())
				{
					continue;
				}
				if(m_extraResolved.contains(query))
				{
					const std::optional<QString>& mapped = m_extraResolved.value(query);
					resolved.insert(query, mapped ? QJsonValue(*mapped) : QJsonValue::Null);
					continue;
				}
				if(m_sessions.contains(query))
				{
					resolved.insert(query, query);
					continue;
				}
				QStringList liveMatches;
				QStringList persistedMatches;
				for(auto it = m_sessions.cbegin(); it != m_sessions.cend(); ++it)
				{
					if(it.value().value(u"name"_s).toString().trimmed() == query)
					{
						if(it.value().value(u"live"_s).toBool(true))
						{
							liveMatches.append(it.key());
						}
						else
						{
							persistedMatches.append(it.key());
						}
					}
				}
				if(liveMatches.size() == 1)
				{
					resolved.insert(query, liveMatches.first());
				}
				else if(liveMatches.isEmpty() && persistedMatches.size() == 1)
				{
					resolved.insert(query, persistedMatches.first());
				}
				else
				{
					resolved.insert(query, QJsonValue::Null);
				}
			}
			m_fake.respond(request, {{u"resolved"_s, resolved}});
		}
		else if(op == u"get_update_status"_s)
		{
			m_fake.respond(request, {{u"status"_s, currentUpdateStatus()}});
		}
		else if(op == u"check_update"_s)
		{
			if(m_holdCheckUpdate)
			{
				m_heldCheckUpdates.append(request);
				return;
			}
			respondCheckUpdate(request);
		}
		else if(op == u"list_releases"_s)
		{
			const bool includePrerelease = request.contains(u"include_prerelease"_s)
				? request.value(u"include_prerelease"_s).toBool(false)
				: defaultIncludePrerelease();
			if(request.value(u"summary_only"_s).toBool(false) && m_hasReleasesCatalog)
			{
				QJsonArray filtered;
				for(const QJsonValue& val : m_releasesCatalog)
				{
					QJsonObject item = val.toObject();
					if(!includePrerelease && item.value(u"prerelease"_s).toBool(false))
					{
						continue;
					}
					item.remove(u"body"_s);
					filtered.append(item);
				}
				m_fake.respond(request, QJsonObject{{u"releases"_s, filtered}, {u"page"_s, 1}, {u"has_more"_s, false}, {u"include_prerelease"_s, includePrerelease}});
				return;
			}
			const int page = request.value(u"page"_s).toInt(1);
			QJsonObject payload = m_releasesPages.value(page);
			if(payload.isEmpty())
			{
				payload = QJsonObject{{u"releases"_s, QJsonArray{}}, {u"page"_s, page}, {u"has_more"_s, false}, {u"include_prerelease"_s, includePrerelease}};
			}
			else if(!payload.contains(u"include_prerelease"_s))
			{
				payload.insert(u"include_prerelease"_s, includePrerelease);
			}
			m_fake.respond(request, payload);
		}
		else if(op == u"get_release_notes"_s)
		{
			if(m_holdReleaseNotes)
			{
				m_heldReleaseNotes.append(request);
				return;
			}
			respondReleaseNotes(request);
		}
		else if(op == u"apply_update"_s)
		{
			QJsonObject st = currentUpdateStatus();
			st[u"phase"_s] = u"downloading"_s;
			m_updateStatus = st;
			m_fake.respond(request, {{u"status"_s, st}});
		}
		else if(op == u"ack_updated"_s)
		{
			QJsonObject st = currentUpdateStatus();
			st.remove(u"just_updated_from"_s);
			m_updateStatus = st;
			m_fake.respond(request, {{u"status"_s, st}});
		}
		else if(op == u"answer_restore"_s)
		{
			if(!m_restoreOffer)
			{
				m_fake.fail(request, u"Nothing to restore."_s, u"no_restore_offer"_s);
				return;
			}
			QJsonArray restoredIds;
			QJsonArray failed;
			if(request.value(u"accept"_s).toBool())
			{
				for(const QJsonValue& value : m_restoreOffer->value(u"sessions"_s).toArray())
				{
					const QJsonObject info = value.toObject().value(u"info"_s).toObject();
					const QString sid = info.value(u"id"_s).toString();
					if(m_sessions.contains(sid))
					{
						m_sessions[sid][u"live"_s] = true;
						restoredIds.append(sid);
					}
					else
					{
						failed.append(QJsonObject{{u"session_id"_s, sid}, {u"name"_s, info.value(u"name"_s)}, {u"error"_s, u"no such session"_s}});
					}
				}
			}
			m_restoreOffer.reset();
			broadcast();
			m_fake.send({{u"kind"_s, u"restore_offer"_s}, {u"offer"_s, QJsonValue::Null}, {u"restored_ids"_s, restoredIds}});
			m_fake.respond(request, {{u"restored_ids"_s, restoredIds}, {u"failed"_s, failed}});
		}
		else
		{
			m_fake.respond(request, {});
		}
	}
	void respondRestoreGroupMember(const QJsonObject& request)
	{
		if(!m_restoreGroupMemberError.isEmpty())
		{
			m_fake.fail(request, m_restoreGroupMemberError);
			return;
		}
		const QString sid = request.value(u"session_id"_s).toString();
		bool restored = false;
		if(m_sessions.contains(sid) && !m_sessions[sid].value(u"live"_s).toBool(true))
		{
			m_sessions[sid][u"live"_s] = true;
			restored = true;
		}
		m_fake.respond(request, {{u"restored"_s, restored}, {u"groups"_s, m_groups}});
		if(restored)
		{
			broadcast();
		}
	}
	void respondAttach(const QJsonObject& request)
	{
		const QString id = request.value(u"session_id"_s).toString();
		QJsonObject info = m_sessions.value(id);
		const bool wasLive = info.value(u"live"_s).toBool(true);
		info[u"live"_s] = true;
		const bool foreground = !m_readonly && request.value(u"foreground"_s).toBool();
		if(foreground)
		{
			if(!m_foregroundIds.contains(id))
			{
				m_foregroundIds.insert(id);
				info[u"attached"_s] = info.value(u"attached"_s).toInt() + 1;
			}
		}
		else if(m_foregroundIds.remove(id))
		{
			info[u"attached"_s] = std::max(0, info.value(u"attached"_s).toInt() - 1);
		}
		m_sessions[id] = info;
		if(!wasLive)
		{
			dismissOffer();
		}
		m_fake.respond(request, {{u"snapshot"_s, QJsonObject{{u"info"_s, info},
		                                                            {u"messages"_s, m_messages.value(id)},
		                                                            {u"pending_questions"_s, m_questions.value(id)},
		                                                            {u"more_before"_s, false}}}});
		broadcast();
	}
	QJsonObject currentUpdateStatus() const
	{
		if(!m_updateStatus.isEmpty())
		{
			return m_updateStatus;
		}
		return QJsonObject{{u"current_version"_s, u"0.24.0"_s},
		                   {u"is_release_build"_s, true},
		                   {u"has_update"_s, false},
		                   {u"can_apply_update"_s, true},
		                   {u"phase"_s, u"idle"_s},
		                   {u"downloaded_bytes"_s, 0}};
	}

	FakeBackend& m_fake;
	QMap<QString, QJsonObject> m_sessions;
	QSet<QString> m_foregroundIds;
	QMap<QString, QJsonArray> m_messages;
	QMap<QString, QJsonArray> m_questions;
	bool m_holdQuestionReply = false;
	QList<QJsonObject> m_heldQuestionReplies;
	QString m_questionError;
	QString m_questionCode;
	QString m_permissionError;
	QString m_permissionCode;
	QString m_listDirsError;
	QString m_listDirsCode;
	QString m_shutdownError;
	QString m_failAttachId;
	QString m_failAttachError;
	QString m_imageData;
	bool m_closeOnShutdown = false;
	int m_created = 0;
	int m_protocol = refgui::proto::ProtocolVersion;
	bool m_readonly = false;
	bool m_holdDetach = false;
	bool m_holdWatchAll = false;
	std::optional<QJsonObject> m_heldDetach;
	bool m_holdAttach = false;
	QList<QJsonObject> m_heldAttaches;
	QJsonArray m_models;
	QJsonArray m_configWarnings;
	QJsonArray m_groups;
	int m_groupSeq = 0;
	int m_pinSeq = 0;
	bool m_holdRestoreGroupMember = false;
	QList<QJsonObject> m_heldRestoreGroupMembers;
	QString m_restoreGroupMemberError;
	QHash<QString, std::optional<QString>> m_extraResolved;
	QString m_resolveError;
	QString m_resolveCode;
	QJsonObject m_updateStatus;
	QJsonObject m_checkUpdateStatus;
	std::optional<QJsonObject> m_checkUpdateCatalog;
	bool m_holdCheckUpdate = false;
	QList<QJsonObject> m_heldCheckUpdates;
	QMap<int, QJsonObject> m_releasesPages;
	QJsonArray m_releasesCatalog;
	bool m_hasReleasesCatalog = false;
	QMap<QString, QJsonObject> m_releaseNotes;
	QMap<QString, QString> m_releaseNotesErrors;
	bool m_holdReleaseNotes = false;
	QList<QJsonObject> m_heldReleaseNotes;
	std::optional<QJsonObject> m_restoreOffer;
	bool defaultIncludePrerelease() const
	{
		if(m_defaultReleasesIncludePrerelease)
		{
			return true;
		}
		const QString version = currentUpdateStatus().value(u"current_version"_s).toString().trimmed();
		const qsizetype plusIdx = version.indexOf(u'+');
		const QString core = plusIdx >= 0 ? version.left(plusIdx) : version;
		const qsizetype dashIdx = core.indexOf(u'-');
		if(dashIdx < 0)
		{
			return false;
		}
		const QString pre = core.sliced(dashIdx + 1).toLower();
		return !pre.isEmpty() && pre != u"dev"_s && !pre.startsWith(u"dev."_s);
	}
	bool m_defaultReleasesIncludePrerelease = false;
};

// An assistant message whose only tool call waits for the user's permission.
QJsonArray awaitingPermission()
{
	const QJsonObject tool{{u"type"_s, u"tool"_s},
	                       {u"call_id"_s, u"call_1"_s},
	                       {u"name"_s, u"edit"_s},
	                       {u"input"_s, QJsonObject()},
	                       {u"state"_s, u"awaiting_permission"_s}};
	return {QJsonObject{{u"id"_s, u"msg_1"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 1}, {u"parts"_s, QJsonArray{tool}}}};
}

QJsonArray delayedTool(const QString& callId = u"call_delay"_s)
{
	const QJsonObject tool{{u"type"_s, u"tool"_s},
	                       {u"call_id"_s, callId},
	                       {u"name"_s, u"bash"_s},
	                       {u"input"_s, QJsonObject{{u"command"_s, u"ls"_s}}},
	                       {u"state"_s, u"delayed"_s},
	                       {u"run_at"_s, 9999999999999LL}};
	return {QJsonObject{{u"id"_s, u"msg_1"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 1}, {u"parts"_s, QJsonArray{tool}}}};
}

// The model asks a question with two options (the first is the default) and a custom answer.
QJsonObject questionRequest()
{
	const QJsonArray options{QJsonObject{{u"label"_s, u"Yes"_s}, {u"description"_s, u"Do it"_s}, {u"default"_s, true}},
	                         QJsonObject{{u"label"_s, u"No"_s}, {u"description"_s, u"Leave it"_s}, {u"default"_s, false}}};
	const QJsonObject question{{u"question"_s, u"Go on?"_s}, {u"header"_s, u"Go"_s}, {u"options"_s, options}, {u"multiple"_s, false}, {u"custom"_s, true}};
	const QJsonObject request{{u"session_id"_s, u"ses_a"_s},
	                          {u"message_id"_s, u"msg_1"_s},
	                          {u"call_id"_s, u"call_q"_s},
	                          {u"questions"_s, QJsonArray{question}},
	                          {u"time"_s, 1}};
	return request;
}

QJsonObject questionEvent()
{
	return {{u"kind"_s, u"event"_s},
	        {u"session_id"_s, u"ses_a"_s},
	        {u"event"_s, QJsonObject{{u"type"_s, u"question"_s}, {u"request"_s, questionRequest()}}}};
}

// What the sidebar row of a session says (IsCurrentRole, IsTileRole).
bool rowFlag(Workspace& workspace, const QString& id, refgui::workspace::SessionListModel::Role role)
{
	const refgui::workspace::SessionListModel* model = workspace.sessions();
	for(int row = 0; row < model->rowCount(); ++row)
	{
		if(model->data(model->index(row, 0), refgui::workspace::SessionListModel::SessionIdRole).toString() == id)
		{
			return model->data(model->index(row, 0), role).toBool();
		}
	}
	return false;
}

struct Fixture
{
	explicit Fixture(int protocol = refgui::proto::ProtocolVersion, bool withSecond = false, const QJsonArray& messagesOfA = {}, const std::function<void(StubServer&)>& prepare = {})
	{
		stub.setProtocol(protocol);
		stub.add(u"ses_a"_s, 1);
		stub.setMessages(u"ses_a"_s, messagesOfA);
		if(withSecond)
		{
			stub.add(u"ses_b"_s, 2);
		}
		if(prepare)
		{
			prepare(stub);
		}
		refgui::cli::LaunchOptions options;
		options.directory = u"/work"_s;
		options.source = Backend::Mode::Remote{{fake.url(), u"token"_s}};
		options.start = {.kind = refgui::cli::SessionStart::Kind::Attach, .sessionId = u"ses_a"_s};
		workspace = std::make_unique<Workspace>(options, dir.filePath(u"gui.json"_s));
		Workspace::setInstance(workspace.get());
		QTRY_VERIFY(workspace->current() != nullptr);
	}

	~Fixture() { Workspace::setInstance(nullptr); }

	// The backend stopped with the sessions of the window open: they go back to history, and its
	// next start offers `sessions` back, with `viewed` in front (StubServer::offerRestore). Returns
	// once the window reconnected and the offer arrived.
	void reconnectWithOffer(const QJsonArray& sessions, const QString& viewed = {})
	{
		const auto* model = workspace->sessions();
		for(int row = 0; row < model->rowCount(); ++row)
		{
			stub.setNotLive(model->data(model->index(row, 0), refgui::workspace::SessionListModel::SessionIdRole).toString());
		}
		stub.offerRestore(sessions, viewed);
		fake.socket()->close();
		QTRY_COMPARE_WITH_TIMEOUT(workspace->restoreOffer().size(), sessions.size(), ReconnectTimeoutMs); // Hello of the new connection
		QTRY_COMPARE(workspace->sessions()->rowCount(), 0); // none of them is live now
		QTest::qWait(settleMs);
	}

	// While the window was disconnected, another front end answered the offer: `restored` are live
	// again and Hello has none of it (StubServer::forgetOffer). Returns once the window
	// reconnected and the live list arrived.
	void reconnectAnsweredElsewhere(const QStringList& restored)
	{
		for(const QString& id : restored)
		{
			stub.setLive(id);
		}
		stub.forgetOffer();
		fake.socket()->close();
		QTRY_COMPARE_WITH_TIMEOUT(workspace->restoreOffer().size(), 0, ReconnectTimeoutMs); // Hello of the new connection
		QTRY_COMPARE(workspace->sessions()->rowCount(), restored.size());
		QTest::qWait(settleMs);
	}

	QTemporaryDir dir;
	FakeBackend fake;
	StubServer stub{fake};
	std::unique_ptr<Workspace> workspace;
};

} // namespace

class TestWorkspace : public QObject
{
	Q_OBJECT

private slots:
	void opensTheSessionFromTheCommandLine();
	void firstConnectionAsksForTheListsBeforeAttaching();
	void newSessionBecomesCurrentAndLetsGoOfTheOld();
	void openingAnotherSessionSwitches();
	void closingTheCurrentSessionOpensAnother();
	void closingTheLastSessionLeavesWorkspaceEmpty();
	void startsEmptyByDefaultAndNewSessionUpdatesCwd();
	void continueOpensNewestOrCreatesFallback();
	void detachCurrentMovesSessionToBackgroundAndSplitFocusEnablesCommands();
	void renameReportsToTheCallback();
	void failedRequestsBecomeToasts();
	void slashCommandsRunTheirHandlers();
	void cyclesAgents();
	void serverToastsArePassedOn();
	void splitViewWatchesAndComesBack();
	void zoomUpgradesTheTileToTheForeground();
	void unzoomKeepsTheTileWhileItsForegroundIsGivenUp();
	void aClosedTileKeepsItsSessionUntilItHasLeft();
	void closingTheCurrentTileSendsNoAttach();
	void aRevivedTileLeavesOnItsOwnTimer();
	void anotherTileGetsTheFocusWhenTheFocusedOneCloses();
	void theSidebarMarksTheFocusedTileAndTheTiles();
	void permissionKeysComeAfterTheGuardAndTakeTheTyping();
	void delayedToolCtrlEnterRunsToolNow();
	void closingTheCurrentSessionLetsGoOfItBeforeItIsDeleted();
	void theSessionInFrontIsTheCurrentOneOrTheFocusedTile();
	void destroyingTheWorkspaceWhileLeavingSplitViewIsSafe();
	void destroyingTheWorkspaceWithADetachOutIsSafe();
	void questionKeysComeAfterTheGuardAndAnswerTheCard();
	void aQuestionAnsweredElsewhereGoesQuietly();
	void aCodedQuestionAnsweredElsewhereGoesQuietly();
	void aPermissionAnsweredElsewhereGoesQuietly();
	void aPermissionSnapshotPreviewIsAttachedToTheToolRow();
	void aRefusedAnswerKeepsTheCardAndSaysWhy();
	void aLostConnectionFreesTheCardAndItCanBeSentAgain();
	void aReplyThatFailsLateLeavesTheNextQuestionAlone();
	void gettingTheKeyboardStartsTheGuardAgain();
	void theTodoListFollowsTheSessionInfo();
	void typingACustomAnswerTakesTheKeysAwayFromTheCard();
	void sessionsHaveTheMethodsCommandsCall();
	void undoPutsThePromptBackIntoTheInputBox();
	void oldBackendOffersARestart();
	void refusedRestartIsAToast();
	void invalidImageDataIsAnError();
	void restartClosingTheConnectionIsQuiet();
	void commandsFollowTheState();
	void listDirsPassesErrorCodeToTheCallback();
	void infoResolvesRootTaskFromLiveSessions();
	void leavingSplitWhileZoomedPromotesZoomedSession();
	void openingNonTileInSplitViewExitsSplitAndShowsTarget();
	void requestCloseSessionConfirmsWhenBusyAndClosesWhenIdle();
	void reloadAndConfigCommandsUpdateStateAndDeduplicateBroadcast();
	void directArgumentsForModelsAgentsVariantsSessionsAndMultiClose();
	void closingOrRemovingZoomedTileClearsZoomAndShowsRemainingTiles();
	void zoomingTileRemovedBeforeAttachFinishesLeavesNoDanglingZoom();
	void historyFiltersPersistAndCreatorFilterIsEphemeralAndAllImagesCollectsOrder();
	void stashControllerGroupLifecycleAndRealtimeSync();
	void splitFilterFiltersByDirectParentAndUserCreated();
	void splitTilesGroupByTaskTree();
	void switchBackendResetsWorkspaceAndConnectsToNewEndpoint();
	void pinningSortsSessionsRefreshesHistoryAndClampsLiveReorder();
	void splitViewThrottlesTileAttachesAndSkipsNoOpVisibleBroadcasts();
	void restoreStashedSessionAtPreservesOrderAcrossBroadcastsRollsBackAndClampsPins();
	void knownSessionsResolvesUniqueNamesAndPrefersLive();
	void resolveSessionsBatchesSameFrameQueriesAndCachesNull();
	void resolveSessionsInvalidatesOnHistoryChangedAndLiveNameChange();
	void resolveSessionsDegradesSilentlyOnUnsupportedServer();
	void updateStatusReleasesPaginationAndParseRichContent();
	void prepareUpdateDialogPrereleaseDefaultAndCheckUpdateRespectsSwitch();
	void checkUpdateCatalogCachingAndLegacyFallback();
	void checkUpdateDiscardsStaleCatalogWhenGenerationChanges();
	void postUpdateReleaseNotesAutoOpensOnceAcrossMultipleWindows();
	void updateApplyingSavesViewSnapshotSilentlyAndRestoresOnNextStartup();
	void observerModeLocksSplitViewSkipsDisallowedRpcsAndResetsOnSwitch();
	void goalCommandManagesGoalAndSendsSetGoalRpc();
	void startupGoalIsSentOnceOnAttachAndCreate();
	void anOfferedSessionStaysOpenUntilRestored();
	void ignoredOfferedSessionsAreClosedAfterAll();
	void failedRestoresAreAnErrorToast();
	void theViewedSessionIsOpenedAfterRestoreWhenNothingIsCurrent();
	void aPromptInADeferredViewAttachesTheSessionFirst();
	void aSettingOfADeferredSessionAttachesItFirst();
	void closingADeferredSessionAttachesItFirst();
	void openingADeferredSessionAttachesItAndEndsTheOffer();
	void anOfferAnsweredElsewhereKeepsTheViewsAndAttachesTheLiveOnes();
	void anOfferIgnoredElsewhereClosesTheViewsWithoutAttaching();
	void theViewedSessionIsNotOpenedInFrontInSplitView();
	void switchingSessionsDoesNotRefetchHistory();
	void rapidSwitchDiscardsStaleAttachRepliesWithoutDetachingLatest();
	void splitTilesTrackAttachedOnlyInfoEventsWithoutSessionsBroadcast();
	void staleZoomAndSingleToSplitAttachesDoNotReviveForegroundOrLeaveBlankTile();
	void chatSessionImageEpochsStayBoundedAndRefreshAfterEviction();
};

void TestWorkspace::opensTheSessionFromTheCommandLine()
{
	Fixture f;

	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
	QCOMPARE(f.workspace->connectionState(), u"connected"_s);
	const auto attaches = f.stub.requests(u"attach"_s);
	QCOMPARE(attaches.size(), 1);
	QVERIFY(attaches.first().value(u"foreground"_s).toBool());
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);
	QTRY_VERIFY(!f.workspace->config()->agents().isEmpty());
}

// The lists and the configuration are asked for first; then the session from the command line is attached.
void TestWorkspace::firstConnectionAsksForTheListsBeforeAttaching()
{
	Fixture f;
	QTRY_VERIFY(f.workspace->current()->isAttached());

	QStringList ops;
	for(const QJsonObject& request : f.fake.requests())
	{
		ops.append(request.value(u"op"_s).toString());
	}
	const QStringList expected{u"hello"_s, u"list_sessions"_s, u"list_history"_s, u"list_history"_s, u"get_config"_s, u"mcp_status"_s, u"list_groups"_s, u"attach"_s};
	QCOMPARE(ops.mid(0, expected.size()), expected);
}

void TestWorkspace::newSessionBecomesCurrentAndLetsGoOfTheOld()
{
	Fixture f;
	QSignalSpy changed(f.workspace.get(), &Workspace::currentChanged);

	f.workspace->newSession(u"/other"_s);

	QTRY_COMPARE(f.workspace->currentId(), u"ses_new1"_s);
	QVERIFY(changed.count() >= 1);
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"detach"_s).first().value(u"session_id"_s).toString(), u"ses_a"_s);
	QCOMPARE(f.stub.requests(u"create_session"_s).first().value(u"cwd"_s).toString(), u"/other"_s);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
}

void TestWorkspace::openingAnotherSessionSwitches()
{
	Fixture f(2, true);

	f.workspace->openSession(u"ses_b"_s);

	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	// The window keeps the chat session of the one it left.
	QVERIFY(f.workspace->session(u"ses_a"_s) != nullptr);
	QTRY_VERIFY(!f.workspace->session(u"ses_a"_s)->isAttached());
}

void TestWorkspace::closingTheCurrentSessionOpensAnother()
{
	Fixture f(2, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);

	f.workspace->closeSession(u"ses_a"_s);

	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QCOMPARE(f.stub.requests(u"close"_s).size(), 1);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);
}

void TestWorkspace::closingTheLastSessionLeavesWorkspaceEmpty()
{
	Fixture f;
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);

	f.workspace->closeSession(u"ses_a"_s);

	QTRY_VERIFY(f.workspace->current() == nullptr);
	QCOMPARE(f.workspace->currentId(), QString());
	QTest::qWait(QuietMs);
	QCOMPARE(f.stub.requests(u"create_session"_s).size(), 0);
}

void TestWorkspace::startsEmptyByDefaultAndNewSessionUpdatesCwd()
{
	QTemporaryDir dir;
	FakeBackend fake;
	StubServer stub(fake);
	stub.add(u"ses_existing"_s, 1, u"/work"_s);

	refgui::cli::LaunchOptions options;
	options.directory = u"/initial"_s;
	options.source = Backend::Mode::Remote{{fake.url(), u"token"_s}};
	options.start = {.kind = refgui::cli::SessionStart::Kind::None,
	                 .agent = u"plan"_s,
	                 .model = refgui::proto::ModelRef{u"anthropic"_s, u"claude-sonnet-4"_s, u"high"_s}};
	Workspace workspace(options, dir.filePath(u"gui.json"_s));
	Workspace::setInstance(&workspace);
	QSignalSpy opened(&workspace, &Workspace::opened);
	QSignalSpy cwdChanged(&workspace, &Workspace::cwdChanged);

	QTRY_COMPARE(opened.count(), 1);
	QCOMPARE(opened.first().first().toString(), QString());
	QCOMPARE(workspace.current(), nullptr);
	QCOMPARE(workspace.currentId(), QString());
	QCOMPARE(workspace.cwd(), u"/initial"_s);
	QCOMPARE(stub.requests(u"create_session"_s).size(), 0);
	QCOMPARE(stub.requests(u"attach"_s).size(), 0);

	// Manual newSession in a chosen folder updates m_cwd and passes CLI agent/model defaults.
	workspace.newSession(u"/chosen/project"_s);
	QTRY_COMPARE(workspace.currentId(), u"ses_new1"_s);
	QCOMPARE(workspace.cwd(), u"/chosen/project"_s);
	QCOMPARE(cwdChanged.count(), 1);
	const QJsonObject firstCreate = stub.requests(u"create_session"_s).first();
	QCOMPARE(firstCreate.value(u"cwd"_s).toString(), u"/chosen/project"_s);
	QCOMPARE(firstCreate.value(u"agent"_s).toString(), u"plan"_s);
	QCOMPARE(firstCreate.value(u"model"_s).toObject().value(u"provider"_s).toString(), u"anthropic"_s);
	QCOMPARE(firstCreate.value(u"model"_s).toObject().value(u"model"_s).toString(), u"claude-sonnet-4"_s);
	QCOMPARE(firstCreate.value(u"model"_s).toObject().value(u"variant"_s).toString(), u"high"_s);

	// Subsequent default newSession uses the last chosen project directory.
	workspace.newSession();
	QTRY_COMPARE(workspace.currentId(), u"ses_new2"_s);
	QCOMPARE(stub.requests(u"create_session"_s).last().value(u"cwd"_s).toString(), u"/chosen/project"_s);
	Workspace::setInstance(nullptr);
}

void TestWorkspace::continueOpensNewestOrCreatesFallback()
{
	QTemporaryDir dir;
	FakeBackend fake;
	StubServer stub(fake);
	stub.add(u"ses_old"_s, 10, u"/work"_s);
	stub.add(u"ses_newest"_s, 20, u"/work"_s);

	{
		refgui::cli::LaunchOptions options;
		options.directory = u"/work"_s;
		options.source = Backend::Mode::Remote{{fake.url(), u"token"_s}};
		options.start = {.kind = refgui::cli::SessionStart::Kind::Continue};
		Workspace workspace(options, dir.filePath(u"gui1.json"_s));
		Workspace::setInstance(&workspace);
		QSignalSpy opened(&workspace, &Workspace::opened);
		QTRY_COMPARE(opened.count(), 1);
		QCOMPARE(opened.first().first().toString(), u"ses_newest"_s);
		QCOMPARE(workspace.currentId(), u"ses_newest"_s);
		QCOMPARE(stub.requests(u"create_session"_s).size(), 0);
		Workspace::setInstance(nullptr);
	}
	{
		refgui::cli::LaunchOptions options;
		options.directory = u"/empty_dir"_s;
		options.source = Backend::Mode::Remote{{fake.url(), u"token"_s}};
		options.start = {.kind = refgui::cli::SessionStart::Kind::Continue};
		Workspace workspace(options, dir.filePath(u"gui2.json"_s));
		Workspace::setInstance(&workspace);
		QSignalSpy opened(&workspace, &Workspace::opened);
		QTRY_COMPARE(opened.count(), 1);
		QCOMPARE(opened.first().first().toString(), u"ses_new1"_s);
		QCOMPARE(workspace.currentId(), u"ses_new1"_s);
		QCOMPARE(stub.requests(u"create_session"_s).size(), 1);
		Workspace::setInstance(nullptr);
	}
}

void TestWorkspace::detachCurrentMovesSessionToBackgroundAndSplitFocusEnablesCommands()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	const auto commandEnabled = [&f](const QString& id) {
		for(const QVariant& entry : f.workspace->commands()->matching({}, false))
		{
			if(entry.toMap().value(u"id"_s).toString() == id)
			{
				return entry.toMap().value(u"enabled"_s).toBool();
			}
		}
		return false;
	};

	// Single view: detachCurrent() detaches ses_a and clears current.
	QVERIFY(commandEnabled(u"detach"_s));
	QVERIFY(commandEnabled(u"models"_s));
	f.workspace->detachCurrent();
	QCOMPARE(f.workspace->current(), nullptr);
	QCOMPARE(f.workspace->currentId(), QString());
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"detach"_s).last().value(u"session_id"_s).toString(), u"ses_a"_s);
	QVERIFY(!commandEnabled(u"detach"_s));
	QVERIFY(!commandEnabled(u"models"_s));

	// Re-open ses_a, enter split view (ses_a hidden as current, ses_b in tiles), then /detach moves ses_a into tiles too.
	f.workspace->openSession(u"ses_a"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QVERIFY(commandEnabled(u"detach"_s));

	QVERIFY(f.workspace->commands()->runSlash(u"/detach"_s));
	QCOMPARE(f.workspace->current(), nullptr);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);
	QVERIFY(!commandEnabled(u"detach"_s));
	QVERIFY(!commandEnabled(u"models"_s)); // no focused tile yet

	// Focusing a tile in split view with m_current == nullptr enables session commands on that tile!
	f.workspace->focusTile(u"ses_b"_s);
	QVERIFY(commandEnabled(u"models"_s));
	QVERIFY(commandEnabled(u"rename"_s));
	QVERIFY(commandEnabled(u"close"_s));
	QVERIFY(!commandEnabled(u"detach"_s)); // unzoomed tile is already in background

	// Zooming enables detach again, and detachCurrent() unzooms back to grid.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->zoomedId(), u"ses_b"_s);
	QVERIFY(commandEnabled(u"detach"_s));
	f.workspace->detachCurrent();
	QCOMPARE(f.workspace->zoomedId(), QString());
	QVERIFY(!commandEnabled(u"detach"_s));
}

void TestWorkspace::renameReportsToTheCallback()
{
	Fixture f;
	QJSEngine engine;
	Workspace::create(nullptr, &engine);
	const QJSValue callback = engine.evaluate(u"var answer; (function(ok, result) { answer = [ok, result]; })"_s);
	QVERIFY2(callback.isCallable(), qPrintable(callback.toString()));

	f.workspace->renameSession(u"ses_a"_s, u"taken"_s, callback);
	QTRY_VERIFY(!engine.globalObject().property(u"answer"_s).isUndefined());
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(0).toBool(), false);
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(1).toString(), u"Invalid title."_s);

	engine.globalObject().setProperty(u"answer"_s, QJSValue());
	f.workspace->renameSession(u"ses_a"_s, u"Mine"_s, callback);
	QTRY_VERIFY(!engine.globalObject().property(u"answer"_s).isUndefined());
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(0).toBool(), true);
	QTRY_COMPARE(f.workspace->sessions()->index(0, 0).data(refgui::workspace::SessionListModel::TitleRole).toString(), u"Mine"_s);
	QTRY_COMPARE(f.workspace->sessions()->index(0, 0).data(refgui::workspace::SessionListModel::DisplayTitleRole).toString(), u"Mine"_s);
}

void TestWorkspace::listDirsPassesErrorCodeToTheCallback()
{
	Fixture f;
	QJSEngine engine;
	Workspace::create(nullptr, &engine);
	const QJSValue callback = engine.evaluate(u"var answer; (function(ok, result, code) { answer = [ok, result, code]; })"_s);
	QVERIFY2(callback.isCallable(), qPrintable(callback.toString()));

	f.stub.failListDirs(u"Directory does not exist: /missing"_s, u"not_found"_s);
	f.workspace->listDirs(u"/missing"_s, callback);
	QTRY_VERIFY(!engine.globalObject().property(u"answer"_s).isUndefined());
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(0).toBool(), false);
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(1).toString(), u"Directory does not exist: /missing"_s);
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(2).toString(), u"not_found"_s);

	engine.globalObject().setProperty(u"answer"_s, QJSValue());
	f.stub.failListDirs({});
	f.workspace->listDirs(u"/work"_s, callback);
	QTRY_VERIFY(!engine.globalObject().property(u"answer"_s).isUndefined());
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(0).toBool(), true);
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(1).property(u"path"_s).toString(), u"/work"_s);
	QCOMPARE(engine.globalObject().property(u"answer"_s).property(2).toString(), QString());
}

void TestWorkspace::failedRequestsBecomeToasts()
{
	Fixture f;
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	f.workspace->renameSession(u"ses_a"_s, u"taken"_s);

	QTRY_COMPARE(toasts.count(), 1);
	QCOMPARE(toasts.first().at(0).toString(), u"error"_s);
	QCOMPARE(toasts.first().at(1).toString(), u"Invalid title."_s);
}

void TestWorkspace::slashCommandsRunTheirHandlers()
{
	Fixture f;
	auto* commands = f.workspace->commands();

	QVERIFY(commands->runSlash(u"/rename Docs"_s));
	QTRY_COMPARE(f.stub.requests(u"set_title"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"set_title"_s).first().value(u"title"_s).toString(), u"Docs"_s);

	QVERIFY(commands->runSlash(u"/peername worker"_s));
	QTRY_COMPARE(f.stub.requests(u"peer_command"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"peer_command"_s).first().value(u"command"_s).toString(), u"peers-name"_s);
	QCOMPARE(f.stub.requests(u"peer_command"_s).first().value(u"args"_s).toString(), u"worker"_s);
	QVERIFY(commands->runSlash(u"/peers-name helper"_s));
	QTRY_COMPARE(f.stub.requests(u"peer_command"_s).size(), 2);
	QCOMPARE(f.stub.requests(u"peer_command"_s).at(1).value(u"command"_s).toString(), u"peers-name"_s);
	QCOMPARE(f.stub.requests(u"peer_command"_s).at(1).value(u"args"_s).toString(), u"helper"_s);
	QVERIFY(commands->runSlash(u"/peername"_s));
	QCOMPARE(f.workspace->dialog(), u"peers"_s);
	QCOMPARE(f.workspace->dialogArgs().value(u"tab"_s).toString(), u"name"_s);
	f.workspace->closeDialog();

	QVERIFY(commands->runSlash(u"/models"_s));
	QCOMPARE(f.workspace->dialog(), u"models"_s);
	QCOMPARE(f.workspace->dialogArgs().value(u"sessionId"_s).toString(), u"ses_a"_s);
	f.workspace->closeDialog();
	QCOMPARE(f.workspace->dialog(), QString());

	// /variant without arguments opens the variants dialog; setVariant() without arguments rotates; clearVariant() sends empty string.
	QVERIFY(commands->run(u"variant"_s));
	QCOMPARE(f.workspace->dialog(), u"variants"_s);
	f.workspace->closeDialog();
	f.workspace->setVariant(u"ses_a"_s);
	QTRY_COMPARE(f.stub.requests(u"set_variant"_s).size(), 1);
	QVERIFY(!f.stub.requests(u"set_variant"_s).first().contains(u"variant"_s) || f.stub.requests(u"set_variant"_s).first().value(u"variant"_s).isNull());
	QVERIFY(!commands->runSlash(u"/no-such-command"_s));
	QVERIFY(commands->run(u"sidebar"_s));
	QVERIFY(!f.workspace->settings()->sidebarVisible());
}

void TestWorkspace::cyclesAgents()
{
	Fixture f;
	QTRY_VERIFY(!f.workspace->config()->agents().isEmpty());

	f.workspace->cycleAgent(u"ses_a"_s, 1);
	QTRY_COMPARE(f.stub.requests(u"set_agent"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"set_agent"_s).first().value(u"agent"_s).toString(), u"plan"_s);

	// The list wraps around, in both directions.
	QTRY_COMPARE(f.workspace->sessions()->index(0, 0).data(refgui::workspace::SessionListModel::AgentRole).toString(), u"plan"_s);
	f.workspace->cycleAgent(u"ses_a"_s, 1);
	QTRY_COMPARE(f.stub.requests(u"set_agent"_s).size(), 2);
	QCOMPARE(f.stub.requests(u"set_agent"_s).last().value(u"agent"_s).toString(), u"build"_s);
	QTRY_COMPARE(f.workspace->sessions()->index(0, 0).data(refgui::workspace::SessionListModel::AgentRole).toString(), u"build"_s);
	f.workspace->cycleAgent(u"ses_a"_s, -1);
	QTRY_COMPARE(f.stub.requests(u"set_agent"_s).size(), 3);
	QCOMPARE(f.stub.requests(u"set_agent"_s).last().value(u"agent"_s).toString(), u"plan"_s);
}

void TestWorkspace::serverToastsArePassedOn()
{
	Fixture f;
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	f.fake.send({{u"kind"_s, u"toast"_s}, {u"level"_s, u"warn"_s}, {u"text"_s, u"Careful"_s}});

	QTRY_COMPARE(toasts.count(), 1);
	QCOMPARE(toasts.first().at(0).toString(), u"warn"_s);
	QCOMPARE(toasts.first().at(1).toString(), u"Careful"_s);
}

void TestWorkspace::splitViewWatchesAndComesBack()
{
	Fixture f(2, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);

	f.workspace->toggleSplit();

	QTRY_VERIFY(f.workspace->isSplitView());
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QTRY_COMPARE(f.stub.requests(u"watch_all"_s).size(), 1);
	QVERIFY(f.stub.requests(u"watch_all"_s).first().value(u"enabled"_s).toBool());
	// The foreground session stays hidden; the background session is attached as a watcher.
	QVERIFY(f.workspace->current()->isForeground());
	QCOMPARE(f.stub.requests(u"detach"_s).size(), 0);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QCOMPARE(f.stub.requests(u"attach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);
	QVERIFY(!f.stub.requests(u"attach"_s).last().value(u"foreground"_s).toBool());
	QCOMPARE(f.workspace->focusedTileId(), QString());
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
	QCOMPARE(f.workspace->tileStage()->placed(), 1);

	f.workspace->focusTile(u"ses_b"_s);
	QCOMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	f.workspace->focusTile({});
	QCOMPARE(f.workspace->focusedTileId(), QString());

	f.workspace->toggleSplit();

	QTRY_VERIFY(!f.workspace->isSplitView());
	QCOMPARE(f.workspace->tiles()->rowCount(), 0);
	// The stage lets the tiles go after their exit animation.
	QCOMPARE(f.workspace->tileStage()->placed(), 0);
	QTRY_COMPARE(f.workspace->tileStage()->rowCount(), 0);
	QTRY_COMPARE(f.stub.requests(u"watch_all"_s).size(), 2);
	QVERIFY(!f.stub.requests(u"watch_all"_s).last().value(u"enabled"_s).toBool());
	QTRY_VERIFY(!f.workspace->session(u"ses_b"_s)->isAttached());
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_a"_s}));
}

void TestWorkspace::zoomUpgradesTheTileToTheForeground()
{
	Fixture f(2, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());

	f.workspace->zoomTile(u"ses_b"_s);

	QCOMPARE(f.workspace->zoomedId(), u"ses_b"_s);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
	QTRY_VERIFY(f.stub.requests(u"attach"_s).last().value(u"foreground"_s).toBool());
	QCOMPARE(f.stub.requests(u"attach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);

	f.workspace->unzoom();
	QCOMPARE(f.workspace->zoomedId(), QString());
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"detach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
}

// The backend still counts the unzoomed session as attached in the foreground until it has answered the detach;
// a sessions update in that time must not take the tile away.
void TestWorkspace::unzoomKeepsTheTileWhileItsForegroundIsGivenUp()
{
	Fixture f(2, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY(f.stub.requests(u"attach"_s).last().value(u"foreground"_s).toBool());
	f.stub.broadcast(); // ses_b counts as attached
	QTest::qWait(settleMs);

	f.stub.holdDetach(true);
	f.workspace->unzoom();
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"detach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);
	f.stub.broadcast(); // still counts as attached
	QTest::qWait(settleMs);

	QCOMPARE(f.workspace->tiles()->rowCount(), 1);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
	QVERIFY(f.workspace->session(u"ses_b"_s)->isAttached());

	f.stub.releaseDetach();
	QTRY_COMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
	QTest::qWait(settleMs);
	QCOMPARE(f.workspace->tiles()->rowCount(), 1);
}

void TestWorkspace::aClosedTileKeepsItsSessionUntilItHasLeft()
{
	Fixture f(2, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	const int lingerMs = 1000;
	f.workspace->tileStage()->setLingerMs(lingerMs);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QPointer<ChatSession> closed = f.workspace->session(u"ses_b"_s);
	QVERIFY(closed != nullptr);

	f.workspace->closeSession(u"ses_b"_s);

	QTRY_COMPARE(f.workspace->tileStage()->placed(), 0);
	QCOMPARE(f.workspace->tileStage()->rowCount(), 1); // the closed tile is still on stage
	QVERIFY(!closed.isNull());
	QTRY_COMPARE_WITH_TIMEOUT(f.workspace->tileStage()->rowCount(), 0, 2 * lingerMs);
	QTRY_VERIFY(closed.isNull());
}

void TestWorkspace::closingTheCurrentTileSendsNoAttach()
{
	Fixture f(2, true);

	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);
	const qsizetype attachesBefore = f.stub.requests(u"attach"_s).size();

	f.workspace->closeSession(u"ses_a"_s);

	QTRY_VERIFY(f.workspace->current() == nullptr);
	QCOMPARE(f.workspace->currentId(), QString());
	QCOMPARE(f.workspace->tiles()->rowCount(), 1);
	QTest::qWait(QuietMs);
	const QList<QJsonObject> attaches = f.stub.requests(u"attach"_s);
	QCOMPARE(attaches.size(), attachesBefore);
	QCOMPARE(toasts.count(), 0);
}

void TestWorkspace::aRevivedTileLeavesOnItsOwnTimer()
{
	Fixture f;
	TileModel tiles;
	TileStage stage(&tiles);
	const int lingerMs = 400;
	stage.setLingerMs(lingerMs);
	ChatSession session(f.workspace->connection().backend(), *f.workspace->config(), u"ses_x"_s);
	tiles.setTiles({&session});
	tiles.setTiles({}); // leaves
	QTest::qWait(lingerMs / 2);
	tiles.setTiles({&session}); // comes back
	tiles.setTiles({}); // leaves again, later than the first time

	// The timer of the first leave is over; it must not take the second one with it.
	QTest::qWait(lingerMs / 2 + lingerMs / 4);
	QCOMPARE(stage.rowCount(), 1);
	QTRY_COMPARE(stage.rowCount(), 0);
}

void TestWorkspace::anotherTileGetsTheFocusWhenTheFocusedOneCloses()
{
	Fixture f(2, true, {}, [](StubServer& stub) { stub.add(u"ses_c"_s, 3); });
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);
	f.workspace->focusTile(u"ses_b"_s);
	QCOMPARE(f.workspace->focusedTileId(), u"ses_b"_s);

	f.workspace->closeSession(u"ses_b"_s);

	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QCOMPARE(f.workspace->focusedTileId(), QString());
}

// The highlighted row is the session in front: in split view the one whose tile has the focus, however it got it.
void TestWorkspace::theSidebarMarksTheFocusedTileAndTheTiles()
{
	using Model = refgui::workspace::SessionListModel;
	Fixture f(2, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	QVERIFY(rowFlag(*f.workspace, u"ses_a"_s, Model::IsCurrentRole));
	QVERIFY(!rowFlag(*f.workspace, u"ses_a"_s, Model::IsTileRole));

	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);

	QVERIFY(rowFlag(*f.workspace, u"ses_a"_s, Model::IsCurrentRole));
	QVERIFY(!rowFlag(*f.workspace, u"ses_a"_s, Model::IsTileRole));
	QVERIFY(rowFlag(*f.workspace, u"ses_b"_s, Model::IsTileRole));

	f.workspace->focusTile(u"ses_b"_s); // what a click or Alt+arrow does
	QVERIFY(rowFlag(*f.workspace, u"ses_b"_s, Model::IsCurrentRole));
	QVERIFY(!rowFlag(*f.workspace, u"ses_a"_s, Model::IsCurrentRole));
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s); // the session that comes back when split view ends

	f.workspace->focusTile({});
	QVERIFY(rowFlag(*f.workspace, u"ses_a"_s, Model::IsCurrentRole));
	QVERIFY(!rowFlag(*f.workspace, u"ses_b"_s, Model::IsCurrentRole));

	f.workspace->toggleSplit();
	QTRY_VERIFY(!f.workspace->isSplitView());
	QTRY_COMPARE(f.stub.requests(u"watch_all"_s).size(), 2); // the requests of leaving are answered
	QTRY_VERIFY(f.workspace->current()->isForeground());
	QTRY_COMPARE(f.workspace->tileStage()->rowCount(), 0);
	QVERIFY(rowFlag(*f.workspace, u"ses_a"_s, Model::IsCurrentRole));
	QVERIFY(!rowFlag(*f.workspace, u"ses_b"_s, Model::IsCurrentRole));
	QVERIFY(!rowFlag(*f.workspace, u"ses_a"_s, Model::IsTileRole));
	QVERIFY(!rowFlag(*f.workspace, u"ses_b"_s, Model::IsTileRole));
}

// Permissions answer immediately (no 350ms guard) via Ctrl+Enter, Ctrl+Shift+Enter, and Esc;
// all plain typing (a/s/d/plain Enter) returns false so the input box keeps it.
void TestWorkspace::permissionKeysComeAfterTheGuardAndTakeTheTyping()
{
	Fixture f(2, false, awaitingPermission());
	ChatSession* session = f.workspace->current();
	QTRY_COMPARE(session->permissionCount(), 1);
	const auto replies = [&] { return f.stub.requests(u"permission_reply"_s); };

	QVERIFY(!session->answerKeysActive());
	QVERIFY(!session->answerKey(Qt::Key_A, u"a"_s, Qt::NoModifier, false)); // does not intercept typing
	QVERIFY(!session->answerKey(Qt::Key_S, u"s"_s, Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_D, u"d"_s, Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_X, u"x"_s, Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_Return, QString(), Qt::NoModifier, false)); // plain Enter stays in composer
	QVERIFY(!session->answerKey(Qt::Key_Enter, QString(), Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_A, u"\x01"_s, Qt::ControlModifier, false)); // Ctrl+A selects all
	QVERIFY(!session->answerKey(Qt::Key_Backspace, u"\b"_s, Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_Left, QString(), Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_Escape, QString(), Qt::ControlModifier, false)); // modified Esc does not deny
	QCOMPARE(replies().size(), 0);

	// Auto-repeat Ctrl+Enter is consumed without sending a reply.
	QVERIFY(session->answerKey(Qt::Key_Return, QString(), Qt::ControlModifier, true));
	QCOMPARE(replies().size(), 0);

	// Ctrl+Enter immediately allows once (no 350ms wait).
	QVERIFY(session->answerKey(Qt::Key_Return, QString(), Qt::ControlModifier, false));
	QTRY_COMPARE(replies().size(), 1);
	QVERIFY(replies().last().value(u"allow"_s).toBool());
	QVERIFY(!replies().last().value(u"always"_s).toBool());
	QCOMPARE(replies().last().value(u"call_id"_s).toString(), u"call_1"_s);

	// Second permission: Ctrl+Shift+Enter allows for session immediately.
	const auto sendPerm = [&](const QString& msgId, const QString& callId) {
		const QJsonObject tool{{u"type"_s, u"tool"_s}, {u"call_id"_s, callId}, {u"name"_s, u"edit"_s}, {u"input"_s, QJsonObject()}, {u"state"_s, u"awaiting_permission"_s}};
		f.fake.send({{u"kind"_s, u"event"_s},
		             {u"session_id"_s, u"ses_a"_s},
		             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
		                                      {u"message"_s, QJsonObject{{u"id"_s, msgId}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2}, {u"parts"_s, QJsonArray{tool}}}}}}});
	};
	sendPerm(u"msg_2"_s, u"call_2"_s);
	QTRY_COMPARE(session->permissionCount(), 2);
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"permission_resolved"_s}, {u"call_id"_s, u"call_1"_s}}}});
	// Simulate part state transition to done for call_1 so oldest becomes call_2.
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"part"_s},
	                                      {u"message_id"_s, u"msg_1"_s},
	                                      {u"index"_s, 0},
	                                      {u"part"_s, QJsonObject{{u"type"_s, u"tool"_s}, {u"call_id"_s, u"call_1"_s}, {u"name"_s, u"edit"_s}, {u"input"_s, QJsonObject()}, {u"state"_s, u"done"_s}}}}}});
	QTRY_COMPARE(session->permissionCount(), 1);
	QVERIFY(session->answerKey(Qt::Key_Return, QString(), Qt::ControlModifier | Qt::ShiftModifier, false));
	QTRY_COMPARE(replies().size(), 2);
	QVERIFY(replies().last().value(u"allow"_s).toBool());
	QVERIFY(replies().last().value(u"always"_s).toBool());
	QCOMPARE(replies().last().value(u"call_id"_s).toString(), u"call_2"_s);

	// Third permission: Esc immediately denies.
	sendPerm(u"msg_3"_s, u"call_3"_s);
	QTRY_COMPARE(session->permissionCount(), 2);
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"permission_resolved"_s}, {u"call_id"_s, u"call_2"_s}}}});
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"part"_s},
	                                      {u"message_id"_s, u"msg_2"_s},
	                                      {u"index"_s, 0},
	                                      {u"part"_s, QJsonObject{{u"type"_s, u"tool"_s}, {u"call_id"_s, u"call_2"_s}, {u"name"_s, u"edit"_s}, {u"input"_s, QJsonObject()}, {u"state"_s, u"done"_s}}}}}});
	QTRY_COMPARE(session->permissionCount(), 1);
	QVERIFY(session->answerKey(Qt::Key_Escape, QString(), Qt::NoModifier, false));
	QTRY_COMPARE(replies().size(), 3);
	QVERIFY(!replies().last().value(u"allow"_s).toBool());
	QVERIFY(!replies().last().value(u"always"_s).toBool());
	QCOMPARE(replies().last().value(u"call_id"_s).toString(), u"call_3"_s);
}

void TestWorkspace::delayedToolCtrlEnterRunsToolNow()
{
	Fixture f(2, false, delayedTool(u"call_delay_42"_s));
	ChatSession* session = f.workspace->current();
	QTRY_VERIFY(session->lastToolDelayed());
	const auto runs = [&] { return f.stub.requests(u"run_tool_now"_s); };

	QVERIFY(!session->answerKeysActive());
	QVERIFY(!session->answerKey(Qt::Key_A, u"a"_s, Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_Return, QString(), Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_Escape, QString(), Qt::NoModifier, false)); // handled by Composer/SessionPane
	QVERIFY(!session->answerKey(Qt::Key_Return, QString(), Qt::ControlModifier | Qt::ShiftModifier, false));
	QVERIFY(session->answerKey(Qt::Key_Return, QString(), Qt::ControlModifier, true)); // auto-repeat consumed without sending
	QCOMPARE(runs().size(), 0);

	QVERIFY(session->answerKey(Qt::Key_Return, QString(), Qt::ControlModifier, false));
	QTRY_COMPARE(runs().size(), 1);
	QCOMPARE(runs().first().value(u"session_id"_s).toString(), u"ses_a"_s);
	QCOMPARE(runs().first().value(u"call_id"_s).toString(), u"call_delay_42"_s);
}

// The card takes the keys by the same route and guard as a permission request.
void TestWorkspace::questionKeysComeAfterTheGuardAndAnswerTheCard()
{
	Fixture f(2);
	ChatSession* session = f.workspace->current();
	f.fake.send(questionEvent());
	QTRY_VERIFY(session->question()->isActive());
	const auto replies = [&] { return f.stub.requests(u"question_reply"_s); };

	QVERIFY(!session->answerKeysActive());
	QVERIFY(!session->answerKey(Qt::Key_Down, QString(), Qt::NoModifier, false)); // the input box has the keys meanwhile
	QTRY_VERIFY(session->answerKeysActive());

	QVERIFY(session->answerKey(Qt::Key_X, u"x"_s, Qt::NoModifier, false)); // typing is the card's
	QVERIFY(session->answerKey(Qt::Key_Return, QString(), Qt::NoModifier, true) && replies().isEmpty()); // a held key does not answer
	QVERIFY(!session->answerKey(Qt::Key_Backspace, u"\b"_s, Qt::NoModifier, false));
	QVERIFY(!session->answerKey(Qt::Key_1, u"1"_s, Qt::ControlModifier, false));
	QVERIFY(session->answerKey(Qt::Key_Down, QString(), Qt::NoModifier, false));
	QVERIFY(session->answerKey(Qt::Key_Return, QString(), Qt::NoModifier, false));

	QTRY_COMPARE(replies().size(), 1);
	QCOMPARE(replies().first().value(u"call_id"_s).toString(), u"call_q"_s);
	QCOMPARE(replies().first().value(u"answers"_s).toArray(), (QJsonArray{QJsonValue(QJsonArray{u"No"_s})}));
	QVERIFY(session->question()->isBusy()); // until the backend says it is resolved
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"question_resolved"_s}, {u"call_id"_s, u"call_q"_s}}}});
	QTRY_VERIFY(!session->question()->isActive());
	QVERIFY(!session->answerKeysActive());
}

void TestWorkspace::aQuestionAnsweredElsewhereGoesQuietly()
{
	Fixture f(2);
	f.stub.failQuestionReply(u"No pending question with that id."_s);
	ChatSession* session = f.workspace->current();
	f.fake.send(questionEvent());
	QTRY_VERIFY(session->question()->isActive());

	session->question()->activateRow(0);

	QTRY_VERIFY(!session->question()->isActive());
	QVERIFY(session->statusText().isEmpty());
}
void TestWorkspace::aCodedQuestionAnsweredElsewhereGoesQuietly()
{
	Fixture f(2);
	f.stub.failQuestionReply(u"different server wording"_s, u"no_pending_question"_s);
	ChatSession* session = f.workspace->current();
	f.fake.send(questionEvent());
	QTRY_VERIFY(session->question()->isActive());

	session->question()->activateRow(0);

	QTRY_VERIFY(!session->question()->isActive());
	QVERIFY(session->statusText().isEmpty());
}

void TestWorkspace::aPermissionAnsweredElsewhereGoesQuietly()
{
	for(const auto& [error, code] : {std::pair{u"different wording"_s, u"no_pending_permission"_s},
	                                  std::pair{u"No pending permission request with that id."_s, QString()}})
	{
		Fixture f(2, false, awaitingPermission());
		f.stub.failPermissionReply(error, code);
		ChatSession* session = f.workspace->current();
		QTRY_COMPARE(session->permissionCount(), 1);

		session->permissionReply(u"call_1"_s, true, false);
		QTRY_COMPARE(f.stub.requests(u"permission_reply"_s).size(), 1);
		QTest::qWait(QuietMs);
		QVERIFY(session->statusText().isEmpty());
	}
}

void TestWorkspace::aPermissionSnapshotPreviewIsAttachedToTheToolRow()
{
	Fixture f(2, false, awaitingPermission());
	ChatSession* session = f.workspace->current();
	QTRY_COMPARE(session->permissionCount(), 1);
	const QJsonObject preview{{u"diff"_s, u"+new\n-old\n"_s}, {u"added"_s, 1}, {u"removed"_s, 1}, {u"truncated"_s, false}};
	const QJsonObject request{{u"session_id"_s, u"ses_a"_s},
	                          {u"message_id"_s, u"msg_1"_s},
	                          {u"call_id"_s, u"call_1"_s},
	                          {u"tool"_s, u"edit"_s},
	                          {u"purpose"_s, u"edit"_s},
	                          {u"input"_s, QJsonObject()},
	                          {u"time"_s, 1},
	                          {u"preview"_s, preview}};
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"permission"_s}, {u"request"_s, request}}}});
	QAbstractItemModel* blocks = session->blocks();
	const int previewRole = blocks->roleNames().key("permissionPreview");
	QTRY_COMPARE(blocks->index(0, 0).data(previewRole).toMap().value(u"added"_s).toInt(), 1);
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"permission_resolved"_s}, {u"call_id"_s, u"call_1"_s}}}});
	QTRY_VERIFY(blocks->index(0, 0).data(previewRole).toMap().isEmpty());
}

void TestWorkspace::aRefusedAnswerKeepsTheCardAndSaysWhy()
{
	Fixture f(2);
	f.stub.failQuestionReply(u"Invalid answers"_s);
	ChatSession* session = f.workspace->current();
	f.fake.send(questionEvent());
	QTRY_VERIFY(session->question()->isActive());

	session->question()->activateRow(0);

	QTRY_COMPARE(session->statusText(), u"Invalid answers"_s);
	QVERIFY(session->question()->isActive());
	QVERIFY(!session->question()->isBusy()); // it can be tried again
}

// The reply is on its way when the connection drops: the card is not stuck, keeps its picks, and the question comes
// back with the snapshot of the new attach.
void TestWorkspace::aLostConnectionFreesTheCardAndItCanBeSentAgain()
{
	Fixture f(2);
	ChatSession* session = f.workspace->current();
	f.fake.send(questionEvent());
	QTRY_VERIFY(session->question()->isActive());
	const auto replies = [&] { return f.stub.requests(u"question_reply"_s); };
	f.stub.holdQuestionReply(true);
	session->question()->activateRow(1); // "No"
	QTRY_COMPARE(replies().size(), 1);
	QVERIFY(session->question()->isBusy());
	f.stub.setQuestions(u"ses_a"_s, QJsonArray{questionRequest()});
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();

	f.fake.socket()->close();

	QTRY_VERIFY_WITH_TIMEOUT(!session->question()->isBusy(), ReconnectTimeoutMs);
	QVERIFY(session->question()->isActive());
	QCOMPARE(session->question()->answers(), (QList<QStringList>{{u"No"_s}})); // the pick stays
	QVERIFY(!session->statusText().isEmpty());
	QTRY_COMPARE_WITH_TIMEOUT(f.stub.requests(u"attach"_s).size(), attaches + 1, ReconnectTimeoutMs);
	QTRY_VERIFY(session->isReady());
	QVERIFY(session->question()->isActive()); // the snapshot brings the same question back, nothing is reset
	QCOMPARE(session->question()->answers(), (QList<QStringList>{{u"No"_s}}));

	f.stub.holdQuestionReply(false);
	session->question()->activateRow(1);

	QTRY_COMPARE(replies().size(), 2);
	QCOMPARE(replies().last().value(u"answers"_s).toArray(), (QJsonArray{QJsonValue(QJsonArray{u"No"_s})}));
	QCOMPARE(replies().last().value(u"call_id"_s).toString(), u"call_q"_s);
}

// Reply A fails after the card has moved on to question B, which is being sent: B stays locked.
void TestWorkspace::aReplyThatFailsLateLeavesTheNextQuestionAlone()
{
	Fixture f(2);
	ChatSession* session = f.workspace->current();
	f.fake.send(questionEvent());
	QTRY_VERIFY(session->question()->isActive());
	f.stub.failQuestionReply(u"Invalid answers"_s);
	f.stub.holdQuestionReply(true); // the refusal comes only when released
	session->question()->activateRow(0);
	QTRY_COMPARE(f.stub.requests(u"question_reply"_s).size(), 1);

	// The question goes away and another one takes its place; its answer is on its way, too.
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"question_resolved"_s}, {u"call_id"_s, u"call_q"_s}}}});
	QTRY_VERIFY(!session->question()->isActive());
	QJsonObject next = questionRequest();
	next[u"call_id"_s] = u"call_r"_s;
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"question"_s}, {u"request"_s, next}}}});
	QTRY_COMPARE(session->question()->callId(), u"call_r"_s);
	session->question()->activateRow(0);
	QTRY_COMPARE(f.stub.requests(u"question_reply"_s).size(), 2);
	QVERIFY(session->question()->isBusy());

	f.stub.releaseQuestionReply(); // the refusal of the first one

	QTRY_COMPARE(session->statusText(), u"Invalid answers"_s);
	QCOMPARE(session->question()->callId(), u"call_r"_s);
	QVERIFY(session->question()->isBusy()); // still waiting for its own answer
	f.stub.releaseQuestionReply();
	QTRY_VERIFY(!session->question()->isBusy());
}

// The guard time starts again when the pane gets the keyboard, for a question (permissions have no guard).
void TestWorkspace::gettingTheKeyboardStartsTheGuardAgain()
{
	Fixture f(2, false, awaitingPermission());
	ChatSession* session = f.workspace->current();
	QTRY_COMPARE(session->permissionCount(), 1);
	QVERIFY(!session->answerKeysActive());

	session->restartAnswerGuard();

	QVERIFY(!session->answerKeysActive());
	QVERIFY(!session->answerKey(Qt::Key_A, u"a"_s, Qt::NoModifier, false));
	QVERIFY(session->answerKey(Qt::Key_Return, QString(), Qt::ControlModifier, false)); // permissions answer immediately
	QTRY_COMPARE(f.stub.requests(u"permission_reply"_s).size(), 1);

	f.fake.send(questionEvent());
	QTRY_VERIFY(session->question()->isActive());
	QVERIFY(!session->answerKeysActive()); // 350ms guard active for question
	QTRY_VERIFY(session->answerKeysActive());
	session->restartAnswerGuard();
	QVERIFY(!session->answerKeysActive());
	QVERIFY(!session->answerKey(Qt::Key_Return, QString(), Qt::NoModifier, false)); // the default is not taken
	QCOMPARE(f.stub.requests(u"question_reply"_s).size(), 0);
	QTRY_VERIFY(session->answerKeysActive());
}

// The status line item and its popup read these properties; the counting is the terminal UI's.
void TestWorkspace::theTodoListFollowsTheSessionInfo()
{
	Fixture f;
	ChatSession* session = f.workspace->current();
	QCOMPARE(session->todoTotal(), 0);
	QVERIFY(session->todoCurrent().isEmpty());
	const auto sendTodos = [&](const QJsonArray& todos) {
		QJsonObject info = f.stub.info(u"ses_a"_s);
		info[u"todos"_s] = todos;
		f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, info}}}});
	};
	const auto item = [](const QString& content, const QString& status) { return QJsonObject{{u"content"_s, content}, {u"status"_s, status}}; };
	QSignalSpy changed(session, &ChatSession::infoChanged);

	sendTodos({item(u"Read the parser"_s, u"completed"_s),
	           item(u"Fix\nthe loop"_s, u"in_progress"_s),
	           item(u"Skipped"_s, u"cancelled"_s),
	           item(u"Run tests"_s, u"pending"_s)});

	QTRY_COMPARE(session->todoTotal(), 3);
	QCOMPARE(session->todoDone(), 1);
	QCOMPARE(session->todoCurrent(), u"Fix the loop"_s); // on one line
	QCOMPARE(session->todoCurrentStatus(), u"in_progress"_s);
	QCOMPARE(session->todoItems().size(), 4); // the popup lists every item, cancelled ones too
	QCOMPARE(session->todoItems().at(2).toMap().value(u"status"_s).toString(), u"cancelled"_s);

	sendTodos({item(u"Read the parser"_s, u"completed"_s), item(u"Run tests"_s, u"completed"_s)});

	QTRY_COMPARE(session->todoDone(), 2);
	QVERIFY(session->todoCurrent().isEmpty()); // all done
	QVERIFY(session->todoCurrentStatus().isEmpty());
	QVERIFY(changed.count() >= 2);
}

void TestWorkspace::typingACustomAnswerTakesTheKeysAwayFromTheCard()
{
	Fixture f(2);
	ChatSession* session = f.workspace->current();
	f.fake.send(questionEvent());
	QTRY_VERIFY(session->question()->isActive());
	QTRY_VERIFY(session->answerKeysActive());

	session->question()->activateRow(2); // "Type your own answer"

	QVERIFY(session->question()->isEditing());
	QVERIFY(!session->answerKeysActive());
	QVERIFY(!session->answerKey(Qt::Key_A, u"a"_s, Qt::NoModifier, false)); // the text field has them
	session->question()->cancelCustom();
	QVERIFY(session->answerKeysActive());
}

// What the sidebar shows the to-do list of: the session in front, which in split view follows the focus.
void TestWorkspace::theSessionInFrontIsTheCurrentOneOrTheFocusedTile()
{
	const auto todo = [](const QString& content, const QString& status) {
		return QJsonObject{{u"content"_s, content}, {u"status"_s, status}};
	};
	Fixture f(2, true, {}, [&](StubServer& stub) {
		// Cancelled items count in neither number.
		stub.setTodos(u"ses_a"_s, {todo(u"Find the bug"_s, u"completed"_s), todo(u"Fix it"_s, u"in_progress"_s), todo(u"Idea"_s, u"cancelled"_s)});
	});
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	QSignalSpy changed(f.workspace.get(), &Workspace::frontSessionChanged);
	ChatSession* a = f.workspace->session(u"ses_a"_s);
	QCOMPARE(f.workspace->frontSession(), a);
	QTRY_COMPARE(a->todoTotal(), 2);
	QCOMPARE(a->todoDone(), 1);
	QCOMPARE(a->todoItems().size(), 3); // shown as they are, the cancelled one too
	// The sidebar reads one value; its parts agree with the separate properties.
	const auto snapshot = [](ChatSession* session) { return session->todo(); };
	QCOMPARE(snapshot(a).value(u"items"_s).toList(), a->todoItems());
	QCOMPARE(snapshot(a).value(u"done"_s).toInt(), 1);
	QCOMPARE(snapshot(a).value(u"total"_s).toInt(), 2);

	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	ChatSession* b = f.workspace->session(u"ses_b"_s);
	QTRY_VERIFY(b->isAttached());
	QCOMPARE(f.workspace->frontSession(), a); // no tile focused yet
	f.workspace->focusTile(u"ses_b"_s);
	QCOMPARE(f.workspace->frontSession(), b);
	QVERIFY(b->todoItems().isEmpty()); // so the section is hidden
	QCOMPARE(b->todoTotal(), 0);
	QVERIFY(snapshot(b).value(u"items"_s).toList().isEmpty());
	// Back to no focused tile: the current session's list is back in front.
	f.workspace->focusTile({});
	QCOMPARE(f.workspace->frontSession(), a);
	QCOMPARE(snapshot(f.workspace->frontSession()).value(u"items"_s).toList().size(), 3);
	QCOMPARE(snapshot(f.workspace->frontSession()).value(u"total"_s).toInt(), 2);
	QCOMPARE(changed.count(), 2);
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s); // focusing does not change the current session

	f.workspace->toggleSplit();
	QTRY_VERIFY(!f.workspace->isSplitView());
	QTRY_COMPARE(f.stub.requests(u"watch_all"_s).size(), 2);
	QTRY_COMPARE(f.workspace->tileStage()->rowCount(), 0);
}

// The window shows the current session under a crossfade that takes a frame or more to start, so it can still show
// the closed session when that is deleted; its pane then read properties of null. The window gets to move on first.
void TestWorkspace::closingTheCurrentSessionLetsGoOfItBeforeItIsDeleted()
{
	Fixture f(2, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	QPointer<ChatSession> closing = f.workspace->current();
	QVERIFY(closing);
	bool announcedInTime = false;
	connect(f.workspace.get(), &Workspace::sessionDropped, this, [&](ChatSession* dropped) {
		announcedInTime = dropped == closing.data() && f.workspace->current() != dropped;
	});

	f.workspace->closeSession(u"ses_a"_s);

	QTRY_VERIFY(announcedInTime);
	QTRY_VERIFY(closing.isNull());
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
}

// Closing the connection resumes the coroutines whose requests are out. leaveSplit() waits for watch_all and then
// goes through the sessions, so they must still exist when the workspace is destroyed with that request unanswered
// (a use after free, found by an address sanitizer run).
void TestWorkspace::destroyingTheWorkspaceWhileLeavingSplitViewIsSafe()
{
	Fixture f(2, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QTRY_COMPARE(f.stub.requests(u"watch_all"_s).size(), 1);

	f.stub.holdWatchAll(true);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.stub.requests(u"watch_all"_s).size(), 2);
	QVERIFY(!f.stub.requests(u"watch_all"_s).last().value(u"enabled"_s).toBool());
	// Leaving ends here: the fixture goes with the request out.
}

// The same for show(), which waits for the old session's detach.
void TestWorkspace::destroyingTheWorkspaceWithADetachOutIsSafe()
{
	Fixture f;
	f.stub.holdDetach(true);
	f.workspace->newSession(u"/other"_s);
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), 1);
}

void TestWorkspace::oldBackendOffersARestart()
{
	constexpr int OldProtocol = refgui::proto::ProtocolVersion - 1;
	Fixture f(OldProtocol);

	QVERIFY(f.workspace->isProtocolOutdated());
	QCOMPARE(f.workspace->protocolVersion(), OldProtocol);
	QCOMPARE(f.workspace->backendVersion(), FakeServerVersion);
	QTRY_VERIFY(f.workspace->canRestartBackend());

	f.workspace->restartBackend();
	QTRY_COMPARE(f.stub.requests(u"shutdown"_s).size(), 1);
}

void TestWorkspace::invalidImageDataIsAnError()
{
	Fixture f;
	ChatSession* session = f.workspace->session(u"ses_a"_s);
	QTRY_VERIFY(session->isAttached());

	f.stub.setImageData(u"not base64!"_s);
	const auto invalid = await(session->fetchImage(u"img_1"_s));
	QVERIFY(invalid.has_value() && !invalid->has_value());
	QCOMPARE(invalid->error().message, u"invalid image data"_s);

	f.stub.setImageData(QString::fromLatin1(QByteArray("png bytes").toBase64()));
	const auto valid = await(session->fetchImage(u"img_1"_s));
	QVERIFY(valid.has_value() && valid->has_value());
	QCOMPARE(**valid, QByteArray("png bytes"));
}

void TestWorkspace::refusedRestartIsAToast()
{
	Fixture f(refgui::proto::ProtocolVersion - 1);
	QTRY_VERIFY(f.workspace->canRestartBackend());
	f.stub.failShutdown(u"sessions are busy"_s);
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	f.workspace->restartBackend();

	QTRY_COMPARE(toasts.count(), 1);
	QCOMPARE(toasts.first().at(0).toString(), refgui::workspace::ToastLevel::Error);
	QCOMPARE(toasts.first().at(1).toString(), u"sessions are busy"_s);
}

// The backend going away is what a restart asks for: the request's "connection closed" is no error.
void TestWorkspace::restartClosingTheConnectionIsQuiet()
{
	Fixture f(refgui::proto::ProtocolVersion - 1);
	QTRY_VERIFY(f.workspace->canRestartBackend());
	f.stub.closeOnShutdown();
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	f.workspace->restartBackend();

	QTRY_COMPARE(f.stub.requests(u"shutdown"_s).size(), 1);
	QTest::qWait(QuietMs);
	for(const QList<QVariant>& toast : std::as_const(toasts))
	{
		QVERIFY2(toast.at(0).toString() != refgui::workspace::ToastLevel::Error, qPrintable(toast.at(1).toString()));
	}
}

void TestWorkspace::commandsFollowTheState()
{
	Fixture f;
	const auto enabled = [&f](const QString& id) {
		for(const QVariant& entry : f.workspace->commands()->matching({}, false))
		{
			if(entry.toMap().value(u"id"_s).toString() == id)
			{
				return entry.toMap().value(u"enabled"_s).toBool();
			}
		}
		return false;
	};

	QVERIFY(enabled(u"new"_s));
	QVERIFY(enabled(u"models"_s));
	QVERIFY(!enabled(u"zoom"_s)); // only in split view
	f.workspace->toggleSplit();
	QTRY_VERIFY(enabled(u"zoom"_s));
}

// The commands call these by name (Workspace::runOnSession), so a rename would only show at run time.
void TestWorkspace::sessionsHaveTheMethodsCommandsCall()
{
	for(const char* method : {"undoLast()", "copyLastReply()", "toggleReasoning()", "toggleDetails()"})
	{
		QVERIFY2(ChatSession::staticMetaObject.indexOfMethod(method) >= 0, method);
	}
}

// ChatSession connects the prompt that Undo takes back to the input box; the two know nothing of each other otherwise.
void TestWorkspace::undoPutsThePromptBackIntoTheInputBox()
{
	Fixture f;
	ChatSession* session = f.workspace->current();
	session->composer()->edit(u"!"_s, 1); // a shell line is being typed
	QVERIFY(session->composer()->shellMode());

	session->undoLast();

	QTRY_VERIFY(session->composer()->text().startsWith(u"take this back"_s)); // the image adds its tag
	QCOMPARE(session->composer()->attachments()->rowCount(), 1);
	QVERIFY(!session->composer()->shellMode()); // it was a prompt
	QVERIFY(f.stub.ops().contains(u"undo"_s));
}

void TestWorkspace::infoResolvesRootTaskFromLiveSessions()
{
	Fixture f(refgui::proto::ProtocolVersion, false, {}, [](StubServer& stub) {
		stub.add(u"ses_sub"_s, 2, u"/work"_s, u"ses_a"_s);
		stub.add(u"ses_leaf"_s, 3, u"/work"_s, u"ses_sub"_s);
	});
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);
	const QVariantMap rootInfo = f.workspace->info(u"ses_a"_s);
	const QVariantMap leafInfo = f.workspace->info(u"ses_leaf"_s);
	QCOMPARE(rootInfo.value(u"rootId"_s).toString(), QString());
	QCOMPARE(leafInfo.value(u"parentId"_s).toString(), u"ses_sub"_s);
	QCOMPARE(leafInfo.value(u"rootId"_s).toString(), u"ses_a"_s);
	QCOMPARE(leafInfo.value(u"rootName"_s).toString(), u"Title ses_a"_s);
}

void TestWorkspace::leavingSplitWhileZoomedPromotesZoomedSession()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	ChatSession* sessionA = f.workspace->session(u"ses_a"_s);
	QVERIFY(sessionA != nullptr && sessionA->isForeground());

	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	ChatSession* sessionB = f.workspace->session(u"ses_b"_s);
	QTRY_VERIFY(sessionB != nullptr && sessionB->isAttached());

	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY(sessionB->isForeground());
	QCOMPARE(f.workspace->zoomedId(), u"ses_b"_s);

	f.workspace->toggleSplit();
	QVERIFY(!f.workspace->isSplitView());
	QCOMPARE(f.workspace->zoomedId(), QString());
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
	QTRY_VERIFY(sessionB->isForeground());
	QTRY_VERIFY(!sessionA->isAttached());
}

void TestWorkspace::openingNonTileInSplitViewExitsSplitAndShowsTarget()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) { stub.addHistory(u"ses_hist"_s, 3); });
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);

	// 1) Clicking the hidden current session in the sidebar leaves split view for ses_a even if ses_b was zoomed.
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isForeground());

	f.workspace->openSession(u"ses_a"_s);
	QVERIFY(!f.workspace->isSplitView());
	QCOMPARE(f.workspace->zoomedId(), QString());
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTRY_VERIFY(f.workspace->session(u"ses_a"_s)->isForeground());
	QTRY_VERIFY(!f.workspace->session(u"ses_b"_s)->isAttached());

	// 2) Clicking a history session while in split view leaves split view and attaches the history session in front.
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());

	f.workspace->openSession(u"ses_hist"_s);
	QVERIFY(!f.workspace->isSplitView());
	QTRY_COMPARE(f.workspace->currentId(), u"ses_hist"_s);
	QTRY_VERIFY(f.workspace->session(u"ses_hist"_s)->isForeground());
	QTRY_VERIFY(!f.workspace->session(u"ses_a"_s)->isAttached());
	QTRY_VERIFY(!f.workspace->session(u"ses_b"_s)->isAttached());
}

void TestWorkspace::requestCloseSessionConfirmsWhenBusyAndClosesWhenIdle()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	f.stub.setState(u"ses_b"_s, u"running"_s);
	QTRY_COMPARE(f.workspace->info(u"ses_b"_s).value(u"activity"_s).toString(), u"running"_s);

	f.workspace->requestCloseSession(u"ses_b"_s);
	QCOMPARE(f.workspace->dialog(), u"close"_s);
	QCOMPARE(f.workspace->dialogArgs().value(u"sessionId"_s).toString(), u"ses_b"_s);
	QCOMPARE(f.stub.requests(u"close"_s).size(), 0);

	f.workspace->closeDialog();
	f.stub.setState(u"ses_b"_s, u"idle"_s);
	QTRY_COMPARE(f.workspace->info(u"ses_b"_s).value(u"activity"_s).toString(), u"idle"_s);

	f.workspace->requestCloseSession(u"ses_b"_s);
	QCOMPARE(f.workspace->dialog(), QString());
	QTRY_COMPARE(f.stub.requests(u"close"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"close"_s).first().value(u"session_id"_s).toString(), u"ses_b"_s);
}

void TestWorkspace::reloadAndConfigCommandsUpdateStateAndDeduplicateBroadcast()
{
	Fixture f;
	QTRY_VERIFY(f.workspace->current() != nullptr);

	// /config opens the ConfigDialog.
	f.workspace->commands()->run(u"config"_s);
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	f.workspace->closeDialog();
	QCOMPARE(f.workspace->dialog(), QString());

	// /reload sends reload_config for the active session's cwd, updates models, and deduplicates ConfigChanged warnings.
	const int getConfigsBefore = int(f.stub.requests(u"get_config"_s).size());
	f.stub.setModels(QJsonArray{QJsonObject{{u"id"_s, u"claude-sonnet-4-5"_s}, {u"provider"_s, u"anthropic"_s}, {u"provider_name"_s, u"Anthropic"_s}, {u"name"_s, u"Claude Sonnet 4.5"_s}}});
	f.stub.setConfigWarnings(QJsonArray{u"bad mcp server entry"_s});
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	f.workspace->commands()->run(u"reload"_s);
	QTRY_COMPARE(f.stub.requests(u"reload_config"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"reload_config"_s).first().value(u"cwd"_s).toString(), u"/work"_s);
	QTRY_COMPARE(f.workspace->config()->models().size(), 1);
	QCOMPARE(f.stub.requests(u"get_config"_s).size(), getConfigsBefore);
	QCOMPARE(toasts.count(), 2);
	QCOMPARE(toasts.at(0).at(0).toString(), refgui::workspace::ToastLevel::Info);
	QCOMPARE(toasts.at(1).at(0).toString(), refgui::workspace::ToastLevel::Warn);
	QVERIFY(toasts.at(1).at(1).toString().contains(u"bad mcp server entry"_s));

	// External ConfigChanged broadcast (from another client) refreshes BackendConfig via get_config.
	toasts.clear();
	f.stub.setModels(QJsonArray{QJsonObject{{u"id"_s, u"gpt-5"_s}, {u"provider"_s, u"openai"_s}, {u"provider_name"_s, u"OpenAI"_s}, {u"name"_s, u"GPT-5"_s}}});
	f.stub.setConfigWarnings(QJsonArray{u"external warning"_s});
	f.fake.send({{u"kind"_s, u"config_changed"_s}, {u"warnings"_s, QJsonArray{u"external warning"_s}}});
	QTRY_COMPARE(f.stub.requests(u"get_config"_s).size(), getConfigsBefore + 1);
	QTRY_COMPARE(f.workspace->config()->models().first().toMap().value(u"id"_s).toString(), u"gpt-5"_s);
	QTRY_COMPARE(toasts.count(), 1);
	QCOMPARE(toasts.at(0).at(0).toString(), refgui::workspace::ToastLevel::Warn);

	// Load the active file as ConfigDialog does on completion.
	auto* editor = f.workspace->configEditor();
	editor->open(f.workspace->effectiveCwd());
	QTRY_VERIFY(!editor->isBusy());
	QVERIFY(editor->errorText().isEmpty());
	QVERIFY(editor->canEdit());
	QVERIFY(editor->isSelectedFileActive());
	QCOMPARE(editor->selectedFile(), u"ref.json"_s);
	QCOMPARE(f.stub.requests(u"reload_config"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"get_config"_s).size(), getConfigsBefore + 1);

	// ConfigEditorController::reloadFromDisk() also suppresses duplicate get_config on config_changed broadcast.
	const qsizetype getConfigsBeforeEditorReload = f.stub.requests(u"get_config"_s).size();
	editor->reloadFromDisk();
	QTRY_VERIFY(!editor->isLoading());
	QCOMPARE(f.stub.requests(u"reload_config"_s).size(), 2);
	QCOMPARE(f.stub.requests(u"get_config"_s).size(), getConfigsBeforeEditorReload);
	QVERIFY(editor->errorText().isEmpty());
}

void TestWorkspace::directArgumentsForModelsAgentsVariantsSessionsAndMultiClose()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) {
		stub.add(u"ses_c"_s, 3);
		stub.addHistory(u"ses_hist"_s, 4);
		stub.setModels(QJsonArray{QJsonObject{{u"id"_s, u"claude-sonnet-4"_s},
		                                      {u"provider"_s, u"anthropic"_s},
		                                      {u"provider_name"_s, u"Anthropic"_s},
		                                      {u"name"_s, u"Claude Sonnet 4"_s},
		                                      {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}}});
	});
	QTRY_COMPARE(f.workspace->config()->models().size(), 1);
	QTRY_VERIFY(f.workspace->historyLoaded());
	auto* commands = f.workspace->commands();
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	// /model (singular alias, case-insensitive) with provider/model#variant, bare id, and unknown warnings.
	QVERIFY(commands->runSlash(u"/MODEL anthropic/claude-sonnet-4#HIGH"_s));
	QTRY_COMPARE(f.stub.requests(u"set_model"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"set_model"_s).last().value(u"model"_s).toObject().value(u"provider"_s).toString(), u"anthropic"_s);
	QCOMPARE(f.stub.requests(u"set_model"_s).last().value(u"model"_s).toObject().value(u"model"_s).toString(), u"claude-sonnet-4"_s);
	QCOMPARE(f.stub.requests(u"set_model"_s).last().value(u"model"_s).toObject().value(u"variant"_s).toString(), u"high"_s);

	QVERIFY(commands->runSlash(u"/model claude-sonnet-4#nope"_s));
	QCOMPARE(toasts.count(), 1);
	QCOMPARE(toasts.last().at(0).toString(), refgui::workspace::ToastLevel::Warn);
	QCOMPARE(f.stub.requests(u"set_model"_s).size(), 1);

	QVERIFY(commands->runSlash(u"/models no-such-model"_s));
	QCOMPARE(toasts.count(), 2);
	QCOMPARE(toasts.last().at(0).toString(), refgui::workspace::ToastLevel::Warn);

	// /variant <v> and /variant default.
	QVERIFY(commands->runSlash(u"/variant low"_s));
	QTRY_COMPARE(f.stub.requests(u"set_variant"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"set_variant"_s).last().value(u"variant"_s).toString(), u"low"_s);
	QVERIFY(commands->runSlash(u"/variant DEFAULT"_s));
	QTRY_COMPARE(f.stub.requests(u"set_variant"_s).size(), 2);
	QVERIFY(f.stub.requests(u"set_variant"_s).last().contains(u"variant"_s));
	QCOMPARE(f.stub.requests(u"set_variant"_s).last().value(u"variant"_s).toString(), QString());

	// /agent (singular alias) and unknown agent warning.
	QVERIFY(commands->runSlash(u"/agent PLAN"_s));
	QTRY_COMPARE(f.stub.requests(u"set_agent"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"set_agent"_s).last().value(u"agent"_s).toString(), u"plan"_s);
	toasts.clear();
	QVERIFY(commands->runSlash(u"/agents ghost"_s));
	QCOMPARE(toasts.count(), 1);
	QCOMPARE(toasts.last().at(0).toString(), refgui::workspace::ToastLevel::Warn);

	// /sessions <s> opens live or history session directly, warns on unknown.
	QVERIFY(commands->runSlash(u"/sessions Title ses_hist"_s));
	QTRY_COMPARE(f.workspace->currentId(), u"ses_hist"_s);
	toasts.clear();
	QVERIFY(commands->runSlash(u"/sessions missing_session"_s));
	QCOMPARE(toasts.count(), 1);
	QCOMPARE(toasts.last().at(0).toString(), refgui::workspace::ToastLevel::Warn);

	// /close-session <s1> <s2> <missing> closes multiple live sessions and warns on unknown token.
	toasts.clear();
	QVERIFY(commands->runSlash(u"/close-session ses_b ses_c nope_ses"_s));
	QTRY_COMPARE(f.stub.requests(u"close"_s).size(), 2);
	QCOMPARE(toasts.count(), 1);
	QVERIFY(toasts.last().at(1).toString().contains(u"nope_ses"_s));
}

void TestWorkspace::closingOrRemovingZoomedTileClearsZoomAndShowsRemainingTiles()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) { stub.add(u"ses_c"_s, 3); });
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QTRY_VERIFY(f.workspace->session(u"ses_c"_s)->isAttached());

	QSignalSpy zoomedSpy(f.workspace.get(), &Workspace::zoomedChanged);
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isForeground());
	QCOMPARE(f.workspace->zoomedId(), u"ses_b"_s);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
	zoomedSpy.clear();

	// Closing the zoomed tile clears zoomedId and makes the remaining tile visible again.
	f.workspace->closeSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QCOMPARE(f.workspace->zoomedId(), QString());
	QVERIFY(zoomedSpy.count() >= 1);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_c"_s}));

	// External removal of a zoomed session also clears zoomedId via syncTiles().
	f.workspace->zoomTile(u"ses_c"_s);
	QTRY_COMPARE(f.workspace->zoomedId(), u"ses_c"_s);
	zoomedSpy.clear();
	f.stub.remove(u"ses_c"_s);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 0);
	QCOMPARE(f.workspace->zoomedId(), QString());
	QVERIFY(zoomedSpy.count() >= 1);
}

void TestWorkspace::zoomingTileRemovedBeforeAttachFinishesLeavesNoDanglingZoom()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) { stub.add(u"ses_c"_s, 3); });
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QTRY_VERIFY(f.workspace->session(u"ses_c"_s)->isAttached());

	// 1) Target tile closes while the previously zoomed tile is giving up the foreground.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isForeground());
	QCOMPARE(f.workspace->zoomedId(), u"ses_b"_s);

	f.stub.holdDetach(true);
	f.workspace->zoomTile(u"ses_c"_s);
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), 1);
	f.stub.remove(u"ses_c"_s);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	f.stub.releaseDetach();
	QTRY_COMPARE(f.workspace->zoomedId(), QString());
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
	QTRY_VERIFY(!f.workspace->session(u"ses_b"_s)->isForeground());

	// 2) Foreground attach fails because the session vanished right before attach arrived.
	f.stub.failAttach(u"ses_b"_s, u"no such session"_s);
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->zoomedId(), QString());
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
}

void TestWorkspace::historyFiltersPersistAndCreatorFilterIsEphemeralAndAllImagesCollectsOrder()
{
	const QJsonArray messages{
		QJsonObject{{u"id"_s, u"m1"_s},
		            {u"role"_s, u"user"_s},
		            {u"time"_s, 1},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"image"_s},
		                                               {u"id"_s, u"img_u1"_s},
		                                               {u"mime"_s, u"image/png"_s},
		                                               {u"data"_s, QString()},
		                                               {u"size"_s, 128},
		                                               {u"name"_s, u"first.png"_s}}}}},
		QJsonObject{{u"id"_s, u"m2"_s},
		            {u"role"_s, u"assistant"_s},
		            {u"time"_s, 2},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"tool"_s},
		                                               {u"call_id"_s, u"c1"_s},
		                                               {u"name"_s, u"read"_s},
		                                               {u"input"_s, QJsonObject()},
		                                               {u"state"_s, u"done"_s},
		                                               {u"images"_s, QJsonArray{QJsonObject{{u"id"_s, u"img_t1"_s}, {u"mime"_s, u"image/png"_s}, {u"data"_s, QString()}, {u"size"_s, 256}}}}}}}},
	};
	Fixture f(refgui::proto::ProtocolVersion, false, messages, [](StubServer& stub) {
		stub.add(u"ses_lead"_s, 2, u"/other"_s);
		stub.addHistory(u"ses_hist_user"_s, 3, u"/work"_s);
		stub.addHistory(u"ses_hist_spawned"_s, 4, u"/other"_s, u"ses_lead"_s);
	});
	QTRY_COMPARE(f.workspace->historyLoaded(), true);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 2);
	QTRY_COMPARE(f.workspace->sessionChoices()->rowCount(), 4);

	// allImages collects both image block and tool block images in display order.
	const QVariantList imgs = f.workspace->current()->allImages();
	QCOMPARE(imgs.size(), 2);
	QCOMPARE(imgs.at(0).toMap().value(u"id"_s).toString(), u"img_u1"_s);
	QCOMPARE(imgs.at(1).toMap().value(u"id"_s).toString(), u"img_t1"_s);

	// Persisted user-created + currentDir filter updates settings and issues list_history with creator & cwd,
	// while keeping sessionChoices and allSessions() unfiltered.
	f.workspace->setHistoryFilter(u"user"_s, true);
	QCOMPARE(f.workspace->historyCreatorFilter(), u"user"_s);
	QVERIFY(f.workspace->historyCurrentDir());
	QCOMPARE(f.workspace->settings()->sidebarHistoryCreatorFilter(), u"user"_s);
	QVERIFY(f.workspace->settings()->sidebarHistoryCurrentDir());
	QTRY_VERIFY(f.stub.requests(u"list_history"_s).last().value(u"creator"_s).toString() == u"user"_s);
	QCOMPARE(f.stub.requests(u"list_history"_s).last().value(u"cwd"_s).toString(), u"/work"_s);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 1);
	QCOMPARE(f.workspace->sessionChoices()->rowCount(), 4);
	QVERIFY(!f.workspace->info(u"ses_hist_spawned"_s).isEmpty());

	// Ephemeral By <creatorId> does NOT overwrite persisted sidebarHistoryCreatorFilter.
	f.workspace->filterHistoryByCreator(u"ses_lead"_s);
	QCOMPARE(f.workspace->historyCreatorFilter(), u"creator"_s);
	QCOMPARE(f.workspace->historyCreatorId(), u"ses_lead"_s);
	QCOMPARE(f.workspace->historyCreatorLabel(), u"Title ses_lead"_s);
	QCOMPARE(f.workspace->settings()->sidebarHistoryCreatorFilter(), u"user"_s);
	QTRY_COMPARE(f.stub.requests(u"list_history"_s).last().value(u"creator"_s).toString(), u"ses_lead"_s);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 0); // currentDir is /work, spawned session is in /other
	QCOMPARE(f.workspace->sessionChoices()->rowCount(), 4);

	// Switching current session to /other re-queries list_history with new effectiveCwd when historyCurrentDir is true.
	f.workspace->openSession(u"ses_lead"_s);
	QTRY_COMPARE(f.workspace->effectiveCwd(), u"/other"_s);
	QTRY_COMPARE(f.stub.requests(u"list_history"_s).last().value(u"cwd"_s).toString(), u"/other"_s);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 1);
	QCOMPARE(f.workspace->sessionChoices()->rowCount(), 4);
}

void TestWorkspace::stashControllerGroupLifecycleAndRealtimeSync()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);

	f.workspace->stash()->stashAll(u"sprint-1"_s);
	QTRY_COMPARE(f.workspace->stash()->groupCount(), 1);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 0);
	QTRY_VERIFY(f.workspace->current() == nullptr);

	const QVariantMap group = f.workspace->stash()->groupsVariant().first().toMap();
	const QString gid = group.value(u"id"_s).toString();
	QCOMPARE(group.value(u"name"_s).toString(), u"sprint-1"_s);
	QCOMPARE(group.value(u"members"_s).toList().size(), 2);

	f.workspace->stash()->renameGroup(gid, u"sprint-renamed"_s);
	QTRY_COMPARE(f.workspace->stash()->groupsVariant().first().toMap().value(u"name"_s).toString(), u"sprint-renamed"_s);

	f.workspace->stash()->setGroupLocked(gid, true);
	QTRY_VERIFY(f.workspace->stash()->groupsVariant().first().toMap().value(u"locked"_s).toBool());

	f.workspace->stash()->restoreGroupMember(gid, u"ses_a"_s);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);

	f.workspace->stash()->restoreGroup(gid);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);

	f.workspace->stash()->removeFromGroup(gid, u"ses_a"_s);
	QTRY_COMPARE(f.workspace->stash()->groupsVariant().first().toMap().value(u"members"_s).toList().size(), 1);

	f.workspace->stash()->setGroupLocked(gid, false);
	f.workspace->stash()->deleteGroup(gid);
	QTRY_COMPARE(f.workspace->stash()->groupCount(), 0);

	// Server-pushed GroupsChangedFrame updates groups reactively.
	f.stub.pushGroups({QJsonObject{{u"id"_s, u"grp_push"_s}, {u"name"_s, u"Pushed"_s}, {u"locked"_s, false}, {u"created_at"_s, 1}, {u"updated_at"_s, 2}, {u"members"_s, QJsonArray()}}});
	QTRY_COMPARE(f.workspace->stash()->groupCount(), 1);
	QCOMPARE(f.workspace->stash()->groupsVariant().first().toMap().value(u"name"_s).toString(), u"Pushed"_s);
}

void TestWorkspace::splitFilterFiltersByDirectParentAndUserCreated()
{
	Fixture f(refgui::proto::ProtocolVersion, false, {}, [](StubServer& stub) {
		stub.add(u"ses_parent"_s, 2);
		stub.add(u"ses_child"_s, 3, u"/work"_s, u"ses_parent"_s);
		stub.add(u"ses_grandchild"_s, 4, u"/work"_s, u"ses_child"_s);
	});
	const int lingerMs = 50;
	f.workspace->tileStage()->setLingerMs(lingerMs);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 3);
	QCOMPARE(f.workspace->splitCreators().size(), 2);
	QTRY_COMPARE(f.stub.requests(u"watch_all"_s).size(), 1);
	QTRY_VERIFY(f.workspace->session(u"ses_parent"_s)->isAttached());
	QTRY_VERIFY(f.workspace->session(u"ses_child"_s)->isAttached());
	QTRY_VERIFY(f.workspace->session(u"ses_grandchild"_s)->isAttached());
	const qsizetype attachesAfterEnter = f.stub.requests(u"attach"_s).size();
	const qsizetype detachesAfterEnter = f.stub.requests(u"detach"_s).size();

	// User-created shows only sessions without a parent; hidden tiles remain attached and retained.
	f.workspace->setSplitFilter(u"user"_s);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_parent"_s}));
	QCOMPARE(f.workspace->tileStage()->placed(), 1);
	QTest::qWait(2 * lingerMs + 50);
	QCOMPARE(f.workspace->tileStage()->rowCount(), 3);
	QVERIFY(f.workspace->session(u"ses_child"_s)->isAttached());
	QVERIFY(f.workspace->session(u"ses_grandchild"_s)->isAttached());

	// Direct-parent filter matches only direct children of ses_parent (not ses_grandchild).
	f.workspace->setSplitFilter(u"ses_parent"_s);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_child"_s}));
	QCOMPARE(f.workspace->splitFilterLabel(), u"Title ses_parent"_s);
	QTest::qWait(2 * lingerMs + 50);
	QCOMPARE(f.workspace->tileStage()->placed(), 1);
	QCOMPARE(f.workspace->tileStage()->rowCount(), 3);
	QVERIFY(f.workspace->session(u"ses_parent"_s)->isAttached());
	QVERIFY(f.workspace->session(u"ses_grandchild"_s)->isAttached());

	// Switching back to all revives retained tiles without re-attaching or detaching.
	f.workspace->setSplitFilter(u"all"_s);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 3);
	QCOMPARE(f.workspace->tileStage()->placed(), 3);
	QCOMPARE(f.workspace->tileStage()->rowCount(), 3);
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attachesAfterEnter);
	QCOMPARE(f.stub.requests(u"detach"_s).size(), detachesAfterEnter);

	// Hide some tiles again and leave split view: retained IDs clear, all tiles retire, and background sessions detach.
	f.workspace->setSplitFilter(u"user"_s);
	QTRY_COMPARE(f.workspace->tileStage()->placed(), 1);
	QTest::qWait(2 * lingerMs + 50);
	QCOMPARE(f.workspace->tileStage()->rowCount(), 3);
	f.workspace->toggleSplit();
	QTRY_VERIFY(!f.workspace->isSplitView());
	QTRY_COMPARE(f.workspace->tileStage()->rowCount(), 0);
	QTRY_VERIFY(!f.workspace->session(u"ses_parent"_s)->isAttached());
	QTRY_VERIFY(!f.workspace->session(u"ses_child"_s)->isAttached());
	QTRY_VERIFY(!f.workspace->session(u"ses_grandchild"_s)->isAttached());
}

void TestWorkspace::splitTilesGroupByTaskTree()
{
	Fixture f(refgui::proto::ProtocolVersion, false, {}, [](StubServer& stub) {
		// Under the current session ses_a, which has no tile of its own: c1 with its child gc1, and c2.
		stub.add(u"ses_c1"_s, 10, u"/work"_s, u"ses_a"_s);
		stub.add(u"ses_gc1"_s, 12, u"/work"_s, u"ses_c1"_s);
		stub.add(u"ses_c2"_s, 11, u"/work"_s, u"ses_a"_s);
		// p1 and p2 hang off the closed ses_p, created either side of c1 and its child.
		stub.add(u"ses_p1"_s, 7, u"/work"_s, u"ses_p"_s);
		stub.add(u"ses_p2"_s, 13, u"/work"_s, u"ses_p"_s);
		// Under closed links the history does not list yet.
		stub.add(u"ses_hc1"_s, 8, u"/work"_s, u"ses_mid"_s);
		stub.add(u"ses_hc2"_s, 4, u"/work"_s, u"ses_root"_s);
		// A user-created session, and one whose parent nobody knows.
		stub.add(u"ses_u"_s, 6);
		stub.add(u"ses_orphan"_s, 5, u"/work"_s, u"ses_gone"_s);
	});
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 9);
	// Groups by their oldest tile, each unknown link a root of its own: ses_root (4), ses_gone (5),
	// ses_u (6), ses_p (7), ses_mid (8), ses_a (10).
	QTRY_COMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_hc2"_s, u"ses_orphan"_s, u"ses_u"_s, u"ses_p1"_s, u"ses_p2"_s, u"ses_hc1"_s, u"ses_c1"_s, u"ses_gc1"_s, u"ses_c2"_s}));

	// The history lists the closed links, which take their descendants' place in the order: the
	// closed ses_mid (1) comes before its sibling hc2 (4) under ses_root, and the closed ses_p (9)
	// keeps p1 and p2 together ahead of c1, although p2 is the youngest of the group.
	f.stub.addHistory(u"ses_root"_s, 0);
	f.stub.addHistory(u"ses_mid"_s, 1, u"/work"_s, u"ses_root"_s);
	f.stub.addHistory(u"ses_p"_s, 9, u"/work"_s, u"ses_a"_s);
	f.workspace->refreshHistory();
	QTRY_COMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_hc1"_s, u"ses_hc2"_s, u"ses_orphan"_s, u"ses_u"_s, u"ses_p1"_s, u"ses_p2"_s, u"ses_c1"_s, u"ses_gc1"_s, u"ses_c2"_s}));
}

void TestWorkspace::switchBackendResetsWorkspaceAndConnectsToNewEndpoint()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	QVERIFY(!f.workspace->isValidBackendUrl(u"http://invalid"_s));
	QVERIFY(f.workspace->isValidBackendUrl(u"ws://127.0.0.1:4000/"_s));

	FakeBackend secondFake;
	StubServer secondStub(secondFake);
	secondStub.add(u"ses_remote"_s, 10);

	QVERIFY(f.workspace->switchBackend(secondFake.url().toString(), u"new_tok"_s, true));
	QCOMPARE(f.workspace->backendSource(), u"saved"_s);
	QCOMPARE(f.workspace->settings()->backendUrl(), secondFake.url().toString());
	QCOMPARE(f.workspace->settings()->backendToken(), u"new_tok"_s);
	QCOMPARE(f.workspace->maskedBackendToken(), u"••••_tok"_s);
	QTRY_COMPARE(f.workspace->connectionState(), u"connected"_s);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);
	QVERIFY(f.workspace->sessions()->indexOf(u"ses_remote"_s) >= 0);
	QVERIFY(f.workspace->sessions()->indexOf(u"ses_a"_s) < 0);
	QVERIFY(f.workspace->current() == nullptr);
}

void TestWorkspace::pinningSortsSessionsRefreshesHistoryAndClampsLiveReorder()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) {
		stub.add(u"ses_c"_s, 3);
		stub.addHistory(u"hist_old"_s, 10);
		stub.addHistory(u"hist_new"_s, 20);
	});
	const auto liveIds = [&]() {
		QStringList out;
		const auto* model = f.workspace->sessions();
		for(int row = 0; row < model->rowCount(); ++row)
		{
			out.append(model->index(row).data(refgui::workspace::SessionListModel::SessionIdRole).toString());
		}
		return out;
	};
	const auto historyIds = [&]() {
		QStringList out;
		const auto* model = f.workspace->history();
		for(int row = 0; row < model->rowCount(); ++row)
		{
			out.append(model->index(row).data(refgui::workspace::SessionListModel::SessionIdRole).toString());
		}
		return out;
	};
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_c"_s, u"ses_b"_s, u"ses_a"_s}));
	QTRY_COMPARE(historyIds(), (QStringList{u"hist_new"_s, u"hist_old"_s}));

	// Pinning ses_a then ses_b puts most-recently-pinned first.
	f.workspace->setSessionPinned(u"ses_a"_s, true);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_a"_s, u"ses_c"_s, u"ses_b"_s}));
	f.workspace->setSessionPinned(u"ses_b"_s, true);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_b"_s, u"ses_a"_s, u"ses_c"_s}));
	QCOMPARE(f.workspace->sessions()->pinnedCount(), 2);

	// Reordering within pinned group works, while dragging across the pin boundary is clamped.
	f.workspace->moveRunningSession(u"ses_a"_s, 0);
	QCOMPARE(liveIds(), (QStringList{u"ses_a"_s, u"ses_b"_s, u"ses_c"_s}));
	f.workspace->moveRunningSession(u"ses_a"_s, 2);
	QCOMPARE(liveIds(), (QStringList{u"ses_b"_s, u"ses_a"_s, u"ses_c"_s}));
	f.workspace->moveRunningSession(u"ses_c"_s, 0);
	QCOMPARE(liveIds(), (QStringList{u"ses_b"_s, u"ses_a"_s, u"ses_c"_s}));

	// Newly pinning ses_c while sidebarRunningOrder is non-empty promotes it to the top of the pinned group.
	f.workspace->setSessionPinned(u"ses_c"_s, true);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_c"_s, u"ses_b"_s, u"ses_a"_s}));
	f.workspace->setSessionPinned(u"ses_c"_s, false);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_b"_s, u"ses_a"_s, u"ses_c"_s}));

	// Pinning a history session updates and sorts history immediately.
	f.workspace->setSessionPinned(u"hist_old"_s, true);
	QTRY_COMPARE(historyIds(), (QStringList{u"hist_old"_s, u"hist_new"_s}));
	QVERIFY(f.workspace->history()->isPinnedAt(0));

	// Server-pushed history_changed refreshes history immediately (e.g. pinned on another client).
	f.stub.setSessionPinnedAt(u"hist_new"_s, 999999);
	const qsizetype historyCallsBefore = f.stub.requests(u"list_history"_s).size();
	f.stub.pushHistoryChanged();
	QTRY_VERIFY(f.stub.requests(u"list_history"_s).size() > historyCallsBefore);
	QTRY_COMPARE(historyIds(), (QStringList{u"hist_new"_s, u"hist_old"_s}));
}

void TestWorkspace::splitViewThrottlesTileAttachesAndSkipsNoOpVisibleBroadcasts()
{
	const QStringList backgroundIds{u"ses_b"_s, u"ses_c"_s, u"ses_d"_s, u"ses_e"_s, u"ses_f"_s};
	Fixture f(refgui::proto::ProtocolVersion, false, {}, [&backgroundIds](StubServer& stub) {
		for(qsizetype i = 0; i < backgroundIds.size(); ++i)
		{
			stub.add(backgroundIds.at(i), static_cast<qint64>(2 + i));
		}
	});
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 6);
	QTRY_VERIFY(f.workspace->current()->isAttached());

	f.stub.holdAttach(true);
	const qsizetype attachesBefore = f.stub.requests(u"attach"_s).size();
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 5);
	QTRY_COMPARE(f.stub.requests(u"watch_all"_s).size(), 1);
	QTRY_COMPARE(f.stub.heldAttachCount(), 2);
	QTest::qWait(QuietMs);
	QCOMPARE(f.stub.heldAttachCount(), 2);
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attachesBefore + 2);

	f.stub.releaseNextAttach();
	QTRY_COMPARE(f.stub.heldAttachCount(), 2);
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attachesBefore + 3);
	f.stub.releaseNextAttach();
	QTRY_COMPARE(f.stub.heldAttachCount(), 2);
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attachesBefore + 4);
	f.stub.releaseNextAttach();
	QTRY_COMPARE(f.stub.heldAttachCount(), 2);
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attachesBefore + 5);
	f.stub.releaseNextAttach();
	QTRY_COMPARE(f.stub.heldAttachCount(), 1);
	f.stub.releaseNextAttach();
	QTRY_COMPARE(f.stub.heldAttachCount(), 0);
	f.stub.holdAttach(false);
	for(const QString& id : backgroundIds)
	{
		QTRY_VERIFY(f.workspace->session(id)->isAttached());
	}
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attachesBefore + 5);

	QSignalSpy visibleSpy(f.workspace.get(), &Workspace::visibleSessionIdsChanged);
	f.stub.setState(u"ses_b"_s, u"running"_s);
	QTRY_COMPARE(f.workspace->info(u"ses_b"_s).value(u"activity"_s).toString(), u"running"_s);
	f.stub.broadcast();
	QTest::qWait(QuietMs);
	QCOMPARE(visibleSpy.count(), 0);

	f.workspace->toggleSplit();
	QTRY_VERIFY(!f.workspace->isSplitView());
	for(const QString& id : backgroundIds)
	{
		QTRY_VERIFY(!f.workspace->session(id)->isAttached());
	}
}

void TestWorkspace::restoreStashedSessionAtPreservesOrderAcrossBroadcastsRollsBackAndClampsPins()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) {
		stub.add(u"ses_c"_s, 3);
		stub.add(u"ses_d"_s, 4);
		stub.add(u"ses_e"_s, 5);
		stub.add(u"ses_p1"_s, 6);
		stub.add(u"ses_p2"_s, 7);
		stub.setSessionPinnedAt(u"ses_p1"_s, 100);
		stub.setSessionPinnedAt(u"ses_p2"_s, 200);
	});
	const auto liveIds = [&]() {
		QStringList out;
		const auto* model = f.workspace->sessions();
		for(int row = 0; row < model->rowCount(); ++row)
		{
			out.append(model->index(row).data(refgui::workspace::SessionListModel::SessionIdRole).toString());
		}
		return out;
	};
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_p2"_s, u"ses_p1"_s, u"ses_e"_s, u"ses_d"_s, u"ses_c"_s, u"ses_b"_s, u"ses_a"_s}));

	f.workspace->stash()->createGroup(u"g"_s, {u"ses_c"_s, u"ses_d"_s, u"ses_e"_s, u"ses_p2"_s}, true);
	QTRY_COMPARE(f.workspace->stash()->groupCount(), 1);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_p1"_s, u"ses_b"_s, u"ses_a"_s}));
	const QString gid = f.workspace->stash()->groupsVariant().first().toMap().value(u"id"_s).toString();
	const QVariantList members = f.workspace->stash()->groupsVariant().first().toMap().value(u"members"_s).toList();
	QVERIFY(members.at(3).toMap().value(u"pinned"_s).toBool());
	QVERIFY(!members.at(0).toMap().value(u"pinned"_s).toBool());

	// Optimistic insertion stays protected across intermediate Sessions broadcasts before RPC completes.
	f.stub.holdRestoreGroupMember(true);
	f.workspace->restoreStashedSessionAt(gid, u"ses_c"_s, 2, false);
	QCOMPARE(f.workspace->settings()->sidebarRunningOrder(), (QStringList{u"ses_p1"_s, u"ses_b"_s, u"ses_c"_s, u"ses_a"_s}));
	f.stub.broadcast();
	QTest::qWait(QuietMs);
	QCOMPARE(f.workspace->settings()->sidebarRunningOrder(), (QStringList{u"ses_p1"_s, u"ses_b"_s, u"ses_c"_s, u"ses_a"_s}));

	// Concurrent second restore and live reorder preserve pending restore slots.
	f.workspace->restoreStashedSessionAt(gid, u"ses_d"_s, 1, false);
	QCOMPARE(f.workspace->settings()->sidebarRunningOrder(), (QStringList{u"ses_p1"_s, u"ses_d"_s, u"ses_b"_s, u"ses_c"_s, u"ses_a"_s}));
	f.workspace->moveRunningSession(u"ses_a"_s, 1);
	QCOMPARE(f.workspace->settings()->sidebarRunningOrder(), (QStringList{u"ses_p1"_s, u"ses_d"_s, u"ses_a"_s, u"ses_b"_s, u"ses_c"_s}));

	f.stub.releaseRestoreGroupMember();
	f.stub.holdRestoreGroupMember(false);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_p1"_s, u"ses_d"_s, u"ses_a"_s, u"ses_b"_s, u"ses_c"_s}));

	// Pin boundaries are clamped separately for unpinned and pinned restores.
	f.workspace->restoreStashedSessionAt(gid, u"ses_e"_s, 0, false);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_p1"_s, u"ses_e"_s, u"ses_d"_s, u"ses_a"_s, u"ses_b"_s, u"ses_c"_s}));
	f.workspace->restoreStashedSessionAt(gid, u"ses_p2"_s, 99, true);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_p1"_s, u"ses_p2"_s, u"ses_e"_s, u"ses_d"_s, u"ses_a"_s, u"ses_b"_s, u"ses_c"_s}));

	// RPC failure rolls back pending order entry and emits error toast.
	QSignalSpy toastSpy(f.workspace.get(), &Workspace::toastRequested);
	f.stub.setRestoreGroupMemberError(u"restore failed"_s);
	f.workspace->restoreStashedSessionAt(gid, u"ses_fail"_s, 2, false);
	QCOMPARE(f.workspace->settings()->sidebarRunningOrder(), (QStringList{u"ses_p1"_s, u"ses_p2"_s, u"ses_fail"_s, u"ses_e"_s, u"ses_d"_s, u"ses_a"_s, u"ses_b"_s, u"ses_c"_s}));
	QTRY_VERIFY(!f.workspace->settings()->sidebarRunningOrder().contains(u"ses_fail"_s));
	QVERIFY(!toastSpy.isEmpty());
	f.stub.setRestoreGroupMemberError({});

	// Non-restored non-live result also rolls back pending order entry.
	f.workspace->restoreStashedSessionAt(gid, u"ses_missing"_s, 2, false);
	QTRY_VERIFY(!f.workspace->settings()->sidebarRunningOrder().contains(u"ses_missing"_s));

	// Already-live member moves directly via moveRunningSession without rollback when restored=false.
	f.workspace->restoreStashedSessionAt(gid, u"ses_a"_s, 2, false);
	QTRY_COMPARE(liveIds(), (QStringList{u"ses_p1"_s, u"ses_p2"_s, u"ses_a"_s, u"ses_e"_s, u"ses_d"_s, u"ses_b"_s, u"ses_c"_s}));
	QTest::qWait(QuietMs);
	QCOMPARE(liveIds(), (QStringList{u"ses_p1"_s, u"ses_p2"_s, u"ses_a"_s, u"ses_e"_s, u"ses_d"_s, u"ses_b"_s, u"ses_c"_s}));
}

void TestWorkspace::knownSessionsResolvesUniqueNamesAndPrefersLive()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) {
		stub.setName(u"ses_a"_s, u"shared"_s);
		stub.setName(u"ses_b"_s, u"beta"_s);
		stub.addHistory(u"ses_h1"_s, 3);
		stub.setName(u"ses_h1"_s, u"shared"_s); // same name as live ses_a: live must win
		stub.addHistory(u"ses_h2"_s, 4);
		stub.setName(u"ses_h2"_s, u"hist_only"_s);
		stub.addHistory(u"ses_h3"_s, 5);
		stub.setName(u"ses_h3"_s, u"dup_hist"_s);
		stub.addHistory(u"ses_h4"_s, 6);
		stub.setName(u"ses_h4"_s, u"dup_hist"_s);
		stub.add(u"ses_c"_s, 7);
		stub.setName(u"ses_c"_s, u"dup_live"_s);
		stub.add(u"ses_d"_s, 8);
		stub.setName(u"ses_d"_s, u"dup_live"_s);
	});
	QTRY_COMPARE(f.workspace->historyLoaded(), true);
	QTRY_VERIFY([&] {
		const QVariantMap known = f.workspace->knownSessions();
		const QVariantMap ids = known.value(u"ids"_s).toMap();
		return ids.contains(u"ses_a"_s) && ids.contains(u"ses_h4"_s) && ids.contains(u"ses_d"_s);
	}());
	const QVariantMap known = f.workspace->knownSessions();
	const QVariantMap ids = known.value(u"ids"_s).toMap();
	const QVariantMap names = known.value(u"names"_s).toMap();
	const QVariantMap labels = known.value(u"labels"_s).toMap();
	QVERIFY(ids.value(u"ses_a"_s).toBool());
	QVERIFY(ids.value(u"ses_h1"_s).toBool());
	QVERIFY(ids.value(u"ses_h2"_s).toBool());
	QCOMPARE(names.value(u"shared"_s).toString(), u"ses_a"_s); // live ses_a takes priority over persisted ses_h1
	QCOMPARE(names.value(u"beta"_s).toString(), u"ses_b"_s);
	QCOMPARE(names.value(u"hist_only"_s).toString(), u"ses_h2"_s);
	QVERIFY(!names.contains(u"dup_hist"_s)); // ambiguous persisted name omitted
	QVERIFY(!names.contains(u"dup_live"_s)); // ambiguous live name omitted
	QCOMPARE(labels.value(u"ses_a"_s).toString(), u"Title ses_a"_s);
	QCOMPARE(labels.value(u"ses_b"_s).toString(), u"Title ses_b"_s);
	QCOMPARE(labels.value(u"ses_h2"_s).toString(), u"Title ses_h2"_s);

	// Updating the live session title via SessionEvent::Info updates labels and emits knownSessionsChanged.
	QSignalSpy knownSpy(f.workspace.get(), &Workspace::knownSessionsChanged);
	QJsonObject updated = f.stub.info(u"ses_a"_s);
	updated[u"title"_s] = u"Renamed Alpha"_s;
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, updated}}}});
	QTRY_COMPARE(f.workspace->knownSessions().value(u"labels"_s).toMap().value(u"ses_a"_s).toString(), u"Renamed Alpha"_s);
	QVERIFY(knownSpy.count() >= 1);
}

void TestWorkspace::resolveSessionsBatchesSameFrameQueriesAndCachesNull()
{
	Fixture f(refgui::proto::ProtocolVersion, false, {}, [](StubServer& stub) {
		stub.addExtraResolved(u"ses_old"_s, u"ses_old"_s);
		stub.addExtraResolved(u"old_worker"_s, u"ses_old"_s);
		stub.addExtraResolved(u"ses_missing"_s, std::nullopt);
		for(int i = 0; i < 105; ++i)
		{
			const QString q = u"ses_bulk_%1"_s.arg(i, 3, 10, QChar(u'0'));
			stub.addExtraResolved(q, q);
		}
	});
	QTRY_COMPARE(f.workspace->historyLoaded(), true);
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_a"_s));

	QSignalSpy knownSpy(f.workspace.get(), &Workspace::knownSessionsChanged);
	f.workspace->requestSessionResolution(u"  ses_old  "_s);
	f.workspace->requestSessionResolution(u"old_worker"_s);
	f.workspace->requestSessionResolution(u"ses_missing"_s);
	f.workspace->requestSessionResolution(u"ses_old"_s);    // duplicate in same frame
	f.workspace->requestSessionResolution(u"ses_a"_s);      // already in local knownSessions
	f.workspace->requestSessionResolution(u"   "_s);        // blank
	QTRY_COMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 1);
	const QJsonArray sentQueries = f.stub.requests(u"resolve_sessions"_s).first().value(u"queries"_s).toArray();
	QCOMPARE(sentQueries, (QJsonArray{u"old_worker"_s, u"ses_missing"_s, u"ses_old"_s}));

	QTRY_VERIFY([&] {
		const QVariantMap known = f.workspace->knownSessions();
		return known.value(u"ids"_s).toMap().value(u"ses_old"_s).toBool()
		       && known.value(u"names"_s).toMap().value(u"old_worker"_s).toString() == u"ses_old"_s;
	}());
	QVERIFY(!f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_missing"_s));
	QVERIFY(knownSpy.count() >= 1);

	// Cached null and resolved entries do not re-query.
	f.workspace->requestSessionResolution(u"ses_missing"_s);
	f.workspace->requestSessionResolution(u"ses_old"_s);
	f.workspace->requestSessionResolution(u"old_worker"_s);
	QTest::qWait(QuietMs);
	QCOMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 1);

	// More than 100 pending queries are chunked into batches of at most 100.
	for(int i = 0; i < 105; ++i)
	{
		f.workspace->requestSessionResolution(u"ses_bulk_%1"_s.arg(i, 3, 10, QChar(u'0')));
	}
	QTRY_COMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 3);
	QCOMPARE(f.stub.requests(u"resolve_sessions"_s).at(1).value(u"queries"_s).toArray().size(), 100);
	QCOMPARE(f.stub.requests(u"resolve_sessions"_s).at(2).value(u"queries"_s).toArray().size(), 5);
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().value(u"ses_bulk_104"_s).toBool());
}

void TestWorkspace::resolveSessionsInvalidatesOnHistoryChangedAndLiveNameChange()
{
	Fixture f(refgui::proto::ProtocolVersion, false, {}, [](StubServer& stub) {
		stub.addExtraResolved(u"ses_old"_s, u"ses_old"_s);
		stub.addExtraResolved(u"ses_late"_s, std::nullopt);
	});
	QTRY_COMPARE(f.workspace->historyLoaded(), true);
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_a"_s));

	f.workspace->requestSessionResolution(u"ses_old"_s);
	f.workspace->requestSessionResolution(u"ses_late"_s);
	QTRY_COMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 1);
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().value(u"ses_old"_s).toBool());
	QVERIFY(!f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_late"_s));

	// Status-only live update neither triggers a delayed history refresh nor invalidates resolved sessions.
	const qsizetype historyCallsBefore = f.stub.requests(u"list_history"_s).size();
	f.stub.setState(u"ses_a"_s, u"running"_s);
	QTest::qWait(1300);
	QCOMPARE(f.stub.requests(u"list_history"_s).size(), historyCallsBefore);
	f.workspace->requestSessionResolution(u"ses_old"_s);
	f.workspace->requestSessionResolution(u"ses_late"_s);
	QTest::qWait(QuietMs);
	QCOMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 1);
	QVERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().value(u"ses_old"_s).toBool());

	// HistoryChanged clears resolved cache (including cached null) so re-query sees updated backend state.
	f.stub.addExtraResolved(u"ses_old"_s, std::nullopt);
	f.stub.addExtraResolved(u"ses_late"_s, u"ses_late"_s);
	QSignalSpy knownSpy(f.workspace.get(), &Workspace::knownSessionsChanged);
	f.stub.pushHistoryChanged();
	QTRY_VERIFY(!f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_old"_s));
	QVERIFY(!knownSpy.isEmpty());

	f.workspace->requestSessionResolution(u"ses_old"_s);
	f.workspace->requestSessionResolution(u"ses_late"_s);
	QTRY_COMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 2);
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().value(u"ses_late"_s).toBool());
	QVERIFY(!f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_old"_s));

	// Live name change invalidates resolved cache as well.
	f.stub.addExtraResolved(u"ses_late"_s, std::nullopt);
	f.stub.setName(u"ses_a"_s, u"alpha"_s);
	f.stub.broadcast();
	QTRY_VERIFY(!f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_late"_s));
	QCOMPARE(f.workspace->knownSessions().value(u"names"_s).toMap().value(u"alpha"_s).toString(), u"ses_a"_s);

	// Reconnecting when historyLoaded is already true emits knownSessionsChanged so offline lookups retry.
	f.stub.addExtraResolved(u"ses_old"_s, u"ses_old"_s);
	f.fake.socket()->close();
	QTRY_VERIFY(f.workspace->connectionState() != u"connected"_s);
	QSignalSpy reconnectKnownSpy(f.workspace.get(), &Workspace::knownSessionsChanged);
	QTRY_COMPARE_WITH_TIMEOUT(f.workspace->connectionState(), u"connected"_s, ReconnectTimeoutMs);
	QVERIFY(!reconnectKnownSpy.isEmpty());
	f.workspace->requestSessionResolution(u"ses_old"_s);
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().value(u"ses_old"_s).toBool());
}

void TestWorkspace::resolveSessionsDegradesSilentlyOnUnsupportedServer()
{
	Fixture f;
	// Generic invalid_request errors do not permanently disable resolve_sessions.
	f.stub.failResolveSessions(u"Temporary failure"_s, u"invalid_request"_s);
	QTRY_COMPARE(f.workspace->historyLoaded(), true);
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_a"_s));

	QSignalSpy toastSpy(f.workspace.get(), &Workspace::toastRequested);
	f.workspace->requestSessionResolution(u"ses_old"_s);
	QTRY_COMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 1);
	QTest::qWait(QuietMs);
	QVERIFY(toastSpy.isEmpty());
	QVERIFY(!f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_old"_s));

	// Unknown-op / unknown-variant failure for resolve_sessions disables it silently on this connection.
	f.stub.failResolveSessions(u"Invalid request: unknown variant `resolve_sessions`"_s);
	f.workspace->requestSessionResolution(u"ses_old"_s);
	QTRY_COMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 2);
	QTest::qWait(QuietMs);
	QVERIFY(toastSpy.isEmpty());
	QVERIFY(!f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_old"_s));

	// Once marked unsupported, later queries do not hit the backend.
	f.workspace->requestSessionResolution(u"ses_other"_s);
	QTest::qWait(QuietMs);
	QCOMPARE(f.stub.requests(u"resolve_sessions"_s).size(), 2);
	QVERIFY(toastSpy.isEmpty());

	// Switching / reconnecting to a backend that supports resolve_sessions clears unsupported state.
	FakeBackend secondFake;
	StubServer secondStub(secondFake);
	secondStub.add(u"ses_new_host"_s, 10);
	secondStub.addExtraResolved(u"ses_other"_s, u"ses_other"_s);
	QVERIFY(f.workspace->switchBackend(secondFake.url().toString(), u"tok"_s, false));
	QTRY_COMPARE(f.workspace->connectionState(), u"connected"_s);
	QTRY_COMPARE(f.workspace->historyLoaded(), true);
	f.workspace->requestSessionResolution(u"ses_other"_s);
	QTRY_COMPARE(secondStub.requests(u"resolve_sessions"_s).size(), 1);
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().value(u"ses_other"_s).toBool());
}

void TestWorkspace::updateStatusReleasesPaginationAndParseRichContent()
{
	const QJsonObject initialStatus{{u"current_version"_s, u"0.24.0"_s},
	                                {u"is_release_build"_s, true},
	                                {u"release_target"_s, u"x86_64-unknown-linux-gnu"_s},
	                                {u"has_update"_s, false},
	                                {u"can_apply_update"_s, true},
	                                {u"phase"_s, u"idle"_s},
	                                {u"downloaded_bytes"_s, 0}};
	const QJsonObject availableStatus{{u"current_version"_s, u"0.24.0"_s},
	                                  {u"is_release_build"_s, true},
	                                  {u"release_target"_s, u"x86_64-unknown-linux-gnu"_s},
	                                  {u"latest_version"_s, u"0.25.0"_s},
	                                  {u"latest_tag"_s, u"v0.25.0"_s},
	                                  {u"latest_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.25.0"_s},
	                                  {u"has_update"_s, true},
	                                  {u"can_apply_update"_s, true},
	                                  {u"phase"_s, u"idle"_s},
	                                  {u"downloaded_bytes"_s, 0}};
	const QJsonObject rel25{{u"tag"_s, u"v0.25.0"_s},
	                        {u"name"_s, u"v0.25.0"_s},
	                        {u"body"_s, u"## Highlights\n\n- Built-in updater"_s},
	                        {u"published_at"_s, u"2026-12-10T10:00:00Z"_s},
	                        {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.25.0"_s},
	                        {u"prerelease"_s, false},
	                        {u"is_current"_s, false},
	                        {u"has_matching_asset"_s, true}};
	const QJsonObject rel24{{u"tag"_s, u"v0.24.0"_s},
	                        {u"name"_s, u"v0.24.0"_s},
	                        {u"body"_s, u"Previous release"_s},
	                        {u"published_at"_s, u"2026-11-20T10:00:00Z"_s},
	                        {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.24.0"_s},
	                        {u"prerelease"_s, false},
	                        {u"is_current"_s, true},
	                        {u"has_matching_asset"_s, true}};
	Fixture f(refgui::proto::ProtocolVersion, false, {}, [&](StubServer& stub) {
		stub.setUpdateStatus(initialStatus);
		stub.setCheckUpdateStatus(availableStatus);
		stub.setReleasesCatalog({rel25, rel24});
		stub.setReleaseNotes(u"v0.25.0"_s, rel25);
		stub.setReleaseNotes(u"v0.24.0"_s, rel24);
	});
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.24.0"_s);
	QVERIFY(!f.workspace->hasUpdate());
	QVERIFY(f.workspace->canApplyUpdate());
	QVERIFY(!f.workspace->updateBusy());
	QVERIFY(!f.workspace->updateChecking());

	f.workspace->checkForUpdates(true);
	QVERIFY(f.workspace->updateChecking());
	QVERIFY(f.workspace->updateBusy());
	QTRY_VERIFY(f.workspace->hasUpdate());
	QTRY_VERIFY(!f.workspace->updateChecking());
	QCOMPARE(f.workspace->updateStatus().value(u"latestVersion"_s).toString(), u"0.25.0"_s);
	QCOMPARE(f.stub.requests(u"check_update"_s).size(), 1);
	QVERIFY(f.stub.requests(u"check_update"_s).first().value(u"force"_s).toBool());
	QVERIFY(!f.stub.requests(u"check_update"_s).first().contains(u"include_prerelease"_s));

	// 1) Full lightweight catalog loads in one summary_only request without page/per_page.
	f.workspace->loadReleases(false);
	QTRY_COMPARE(f.workspace->releases().size(), 2);
	QCOMPARE(f.workspace->releases().at(0).toMap().value(u"tag"_s).toString(), u"v0.25.0"_s);
	QCOMPARE(f.workspace->releases().at(1).toMap().value(u"tag"_s).toString(), u"v0.24.0"_s);
	QCOMPARE(f.stub.requests(u"list_releases"_s).size(), 1);
	const QJsonObject firstListReq = f.stub.requests(u"list_releases"_s).first();
	QVERIFY(!firstListReq.contains(u"page"_s));
	QVERIFY(!firstListReq.contains(u"per_page"_s));
	QVERIFY(!firstListReq.contains(u"include_prerelease"_s));
	QCOMPARE(firstListReq.value(u"summary_only"_s).toBool(), true);

	// 2) Non-force loadReleases reuses cached catalog for the same includePrerelease filter.
	f.workspace->loadReleases(false);
	QCOMPARE(f.stub.requests(u"list_releases"_s).size(), 1);

	// 3) Force reload and toggling includePrerelease re-fetch the catalog.
	f.workspace->loadReleases(true);
	QTRY_COMPARE(f.stub.requests(u"list_releases"_s).size(), 2);
	QTRY_COMPARE(f.workspace->releases().size(), 2);
	f.workspace->setReleasesIncludePrerelease(true);
	QTRY_VERIFY(f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(f.stub.requests(u"list_releases"_s).size(), 3);
	QVERIFY(f.stub.requests(u"list_releases"_s).last().value(u"include_prerelease"_s).toBool());
	QCOMPARE(f.stub.requests(u"list_releases"_s).last().value(u"summary_only"_s).toBool(), true);
	QTRY_VERIFY(!f.workspace->releasesLoading());

	// 4) On-demand single release notes fetch does NOT cache across repeated calls.
	f.workspace->loadReleaseNotes(u"v0.25.0"_s);
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QCOMPARE(f.workspace->releaseDetailTag(), u"v0.25.0"_s);
	QCOMPARE(f.workspace->selectedReleaseDetail().value(u"body"_s).toString(), u"## Highlights\n\n- Built-in updater"_s);
	QVERIFY(f.workspace->releaseDetailError().isEmpty());
	QCOMPARE(f.stub.requests(u"get_release_notes"_s).size(), 1);
	f.workspace->loadReleaseNotes(u"v0.25.0"_s);
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QCOMPARE(f.stub.requests(u"get_release_notes"_s).size(), 2);

	// 5) Rapid switching ignores stale responses (generation guard).
	f.stub.holdReleaseNotes(true);
	f.workspace->loadReleaseNotes(u"v0.25.0"_s);
	QVERIFY(f.workspace->loadingReleaseDetail());
	QCOMPARE(f.workspace->releaseDetailTag(), u"v0.25.0"_s);
	f.workspace->loadReleaseNotes(u"v0.24.0"_s);
	QCOMPARE(f.workspace->releaseDetailTag(), u"v0.24.0"_s);
	QTRY_COMPARE(f.stub.heldReleaseNotes().size(), 2);
	const QList<QJsonObject> held = f.stub.heldReleaseNotes();
	f.stub.clearHeldReleaseNotes();
	f.stub.holdReleaseNotes(false);
	f.stub.respondReleaseNotes(held.at(1)); // v0.24.0 arrives first
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QCOMPARE(f.workspace->selectedReleaseDetail().value(u"tag"_s).toString(), u"v0.24.0"_s);
	f.stub.setReleaseNotesError(u"v0.25.0"_s, u"stale failure"_s);
	f.stub.respondReleaseNotes(held.at(0)); // stale v0.25.0 fails late; must be ignored
	QTest::qWait(20);
	QCOMPARE(f.workspace->selectedReleaseDetail().value(u"tag"_s).toString(), u"v0.24.0"_s);
	QVERIFY(f.workspace->releaseDetailError().isEmpty());
	f.stub.setReleaseNotesError(u"v0.25.0"_s, {});

	// 6) Single release fetch failure sets releaseDetailError; retry recovers.
	f.stub.setReleaseNotesError(u"v0.24.0"_s, u"GitHub rate limited"_s);
	f.workspace->loadReleaseNotes(u"v0.24.0"_s);
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QCOMPARE(f.workspace->releaseDetailError(), u"GitHub rate limited"_s);
	QVERIFY(f.workspace->selectedReleaseDetail().isEmpty());
	f.stub.setReleaseNotesError(u"v0.24.0"_s, {});
	f.workspace->loadReleaseNotes(u"v0.24.0"_s);
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QVERIFY(f.workspace->releaseDetailError().isEmpty());
	QCOMPARE(f.workspace->selectedReleaseDetail().value(u"body"_s).toString(), u"Previous release"_s);

	// 7) Switching backend / disconnecting clears both catalog cache and release detail.
	FakeBackend secondFake;
	StubServer secondStub(secondFake);
	secondStub.setUpdateStatus(initialStatus);
	secondStub.setReleasesCatalog({rel25});
	QVERIFY(f.workspace->switchBackend(secondFake.url().toString(), u"tok2"_s, false));
	QVERIFY(f.workspace->releases().isEmpty());
	QVERIFY(f.workspace->selectedReleaseDetail().isEmpty());
	QVERIFY(f.workspace->releaseDetailTag().isEmpty());
	QVERIFY(f.workspace->releaseDetailError().isEmpty());
	QTRY_COMPARE(f.workspace->connectionState(), u"connected"_s);
	f.workspace->loadReleases(false);
	QTRY_COMPARE(f.workspace->releases().size(), 1);
	QCOMPARE(secondStub.requests(u"list_releases"_s).size(), 1);

	f.workspace->applyUpdate(u"v0.25.0"_s);
	QVERIFY(f.workspace->updateBusy());
	QVERIFY(!f.workspace->updateChecking());
	QTRY_COMPARE(secondStub.requests(u"apply_update"_s).size(), 1);
	QCOMPARE(secondStub.requests(u"apply_update"_s).first().value(u"tag"_s).toString(), u"v0.25.0"_s);
	QTRY_VERIFY(f.workspace->updateBusy());
	QVERIFY(!f.workspace->updateChecking());

	QJsonObject progress = availableStatus;
	progress[u"phase"_s] = u"downloading"_s;
	progress[u"downloaded_bytes"_s] = 4096;
	progress[u"total_bytes"_s] = 8192;
	secondStub.pushUpdateStatus(progress);
	QTRY_COMPARE(f.workspace->updateStatus().value(u"downloadedBytes"_s).toLongLong(), qint64(4096));
	QCOMPARE(f.workspace->updateStatus().value(u"totalBytes"_s).toLongLong(), qint64(8192));

	const QVariantList segments = f.workspace->parseRichContent(u"## Notes\n\n```cpp\nint x = 1;\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n"_s);
	QStringList kinds;
	for(const QVariant& item : segments)
	{
		kinds.append(item.toMap().value(u"kind"_s).toString());
	}
	QVERIFY(kinds.contains(u"markdown"_s));
	QVERIFY(kinds.contains(u"code"_s));
	QVERIFY(kinds.contains(u"table"_s));
}

void TestWorkspace::prepareUpdateDialogPrereleaseDefaultAndCheckUpdateRespectsSwitch()
{
	const auto makeStatus = [](const QString& version) {
		return QJsonObject{{u"current_version"_s, version},
		                   {u"is_release_build"_s, true},
		                   {u"has_update"_s, false},
		                   {u"can_apply_update"_s, true},
		                   {u"phase"_s, u"idle"_s},
		                   {u"downloaded_bytes"_s, 0}};
	};
	Fixture f(refgui::proto::ProtocolVersion, false, {}, [&](StubServer& stub) {
		stub.setUpdateStatus(makeStatus(u"0.2.7-rc.7"_s));
	});
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7-rc.7"_s);

	// Before UpdateDialog is ever prepared, checkForUpdates on a prerelease build sends include_prerelease: true.
	QVERIFY(!f.workspace->releasesIncludePrerelease());
	f.workspace->checkForUpdates(true);
	QTRY_COMPARE(f.stub.requests(u"check_update"_s).size(), 1);
	QVERIFY(f.stub.requests(u"check_update"_s).last().contains(u"include_prerelease"_s));
	QVERIFY(f.stub.requests(u"check_update"_s).last().value(u"include_prerelease"_s).toBool());
	QTRY_VERIFY(!f.workspace->updateBusy());

	// Prerelease build defaults Include prereleases to ON without userToggled tracking.
	f.workspace->prepareUpdateDialog();
	QVERIFY(f.workspace->releasesIncludePrerelease());

	// Dialog Check button uses checkForUpdatesWithPrerelease to forward the explicit toggle value.
	f.workspace->checkForUpdatesWithPrerelease(true, f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(f.stub.requests(u"check_update"_s).size(), 2);
	QVERIFY(f.stub.requests(u"check_update"_s).last().contains(u"include_prerelease"_s));
	QVERIFY(f.stub.requests(u"check_update"_s).last().value(u"include_prerelease"_s).toBool());
	QTRY_VERIFY(!f.workspace->updateBusy());

	f.workspace->setReleasesIncludePrerelease(false);
	QVERIFY(!f.workspace->releasesIncludePrerelease());
	f.workspace->checkForUpdatesWithPrerelease(true, f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(f.stub.requests(u"check_update"_s).size(), 3);
	QVERIFY(f.stub.requests(u"check_update"_s).last().contains(u"include_prerelease"_s));
	QVERIFY(!f.stub.requests(u"check_update"_s).last().value(u"include_prerelease"_s).toBool());
	QTRY_VERIFY(!f.workspace->updateBusy());
	QTRY_VERIFY(!f.workspace->releasesLoading());

	// Re-preparing the dialog preserves the loaded filter while m_releasesLoaded is true;
	// reloadConfig() clears the loaded state so prepareUpdateDialog() re-derives the default from the running version.
	f.workspace->prepareUpdateDialog();
	QVERIFY(!f.workspace->releasesIncludePrerelease());
	QSignalSpy reloadToastSpy(f.workspace.get(), &Workspace::toastRequested);
	const qsizetype preReloadCount = f.stub.requests(u"reload_config"_s).size();
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.stub.requests(u"reload_config"_s).size(), preReloadCount + 1);
	QTRY_COMPARE(reloadToastSpy.count(), 1);
	f.workspace->prepareUpdateDialog();
	QVERIFY(f.workspace->releasesIncludePrerelease());

	// On a stable build before prepareUpdateDialog(), checkForUpdates omits include_prerelease so the server honors ref.json.
	const QJsonObject stableStatus = makeStatus(u"0.2.7"_s);
	f.stub.setUpdateStatus(stableStatus);
	f.stub.pushUpdateStatus(stableStatus);
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7"_s);
	f.workspace->checkForUpdates(true);
	QTRY_COMPARE(f.stub.requests(u"check_update"_s).size(), 4);
	QVERIFY(!f.stub.requests(u"check_update"_s).last().contains(u"include_prerelease"_s));
	QTRY_VERIFY(!f.workspace->updateBusy());

	// Stable and -dev builds default Include prereleases to OFF.
	f.workspace->prepareUpdateDialog();
	QVERIFY(!f.workspace->releasesIncludePrerelease());
	// On a stable build with server-side update.prerelease = true, initial load omits include_prerelease and syncs ON in one fetch.
	const qsizetype listCountBefore = f.stub.requests(u"list_releases"_s).size();
	f.stub.setDefaultReleasesIncludePrerelease(true);
	f.workspace->prepareUpdateDialog();
	QVERIFY(!f.workspace->releasesIncludePrerelease());
	f.workspace->loadReleases(true);
	QTRY_COMPARE(f.stub.requests(u"list_releases"_s).size(), listCountBefore + 1);
	QVERIFY(!f.stub.requests(u"list_releases"_s).last().contains(u"include_prerelease"_s));
	QTRY_VERIFY(f.workspace->releasesIncludePrerelease());
	QCOMPARE(f.stub.requests(u"list_releases"_s).size(), listCountBefore + 1);
	f.stub.setDefaultReleasesIncludePrerelease(false);
	const qsizetype reloadCountBefore = f.stub.requests(u"reload_config"_s).size();
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.stub.requests(u"reload_config"_s).size(), reloadCountBefore + 1);
	QTRY_VERIFY(!f.workspace->releasesIncludePrerelease());
	QVERIFY(f.workspace->releases().isEmpty());
	f.stub.pushUpdateStatus(makeStatus(u"0.2.7-dev"_s));
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7-dev"_s);
	f.workspace->prepareUpdateDialog();
	QVERIFY(!f.workspace->releasesIncludePrerelease());

	f.stub.pushUpdateStatus(makeStatus(u"0.2.7-dev.1"_s));
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7-dev.1"_s);
	f.workspace->prepareUpdateDialog();
	QVERIFY(!f.workspace->releasesIncludePrerelease());

	f.stub.pushUpdateStatus(makeStatus(u"0.2.7-beta.1+g12345"_s));
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7-beta.1+g12345"_s);
	f.workspace->prepareUpdateDialog();
	QVERIFY(f.workspace->releasesIncludePrerelease());
}

void TestWorkspace::postUpdateReleaseNotesAutoOpensOnceAcrossMultipleWindows()
{
	QTemporaryDir stateDir;
	QVERIFY(stateDir.isValid());
	const QByteArray prevStateDir = qgetenv("REF_STATE_DIR");
	qputenv("REF_STATE_DIR", stateDir.path().toUtf8());
	const auto restoreEnv = qScopeGuard([&prevStateDir] {
		if(prevStateDir.isEmpty())
		{
			qunsetenv("REF_STATE_DIR");
		}
		else
		{
			qputenv("REF_STATE_DIR", prevStateDir);
		}
	});

	FakeBackend fake;
	StubServer stub(fake);
	stub.add(u"ses_a"_s, 1);
	stub.setUpdateStatus(QJsonObject{{u"current_version"_s, u"0.25.0"_s},
	                                 {u"is_release_build"_s, true},
	                                 {u"has_update"_s, false},
	                                 {u"can_apply_update"_s, true},
	                                 {u"phase"_s, u"idle"_s},
	                                 {u"downloaded_bytes"_s, 0},
	                                 {u"just_updated_from"_s, u"0.24.0"_s}});

	refgui::cli::LaunchOptions opts;
	opts.directory = u"/work"_s;
	opts.source = Backend::Mode::Remote{{fake.url(), u"tok"_s}};
	opts.start = {.kind = refgui::cli::SessionStart::Kind::None};

	Workspace w1(opts, stateDir.filePath(u"gui1.json"_s));
	QTRY_COMPARE(w1.dialog(), u"update"_s);
	QVERIFY(w1.dialogArgs().value(u"autoOpened"_s).toBool());
	QVERIFY(w1.dialogArgs().value(u"highlightCurrent"_s).toBool());
	QCOMPARE(w1.dialogArgs().value(u"fromVersion"_s).toString(), u"0.24.0"_s);
	QTRY_COMPARE(stub.requests(u"ack_updated"_s).size(), 1);

	// Even if a second relaunched window receives the un-acked just_updated_from status, the claim lock prevents duplicate auto-open.
	stub.setUpdateStatus(QJsonObject{{u"current_version"_s, u"0.25.0"_s},
	                                 {u"is_release_build"_s, true},
	                                 {u"has_update"_s, false},
	                                 {u"can_apply_update"_s, true},
	                                 {u"phase"_s, u"idle"_s},
	                                 {u"downloaded_bytes"_s, 0},
	                                 {u"just_updated_from"_s, u"0.24.0"_s}});
	Workspace w2(opts, stateDir.filePath(u"gui2.json"_s));
	QTRY_COMPARE(w2.connectionState(), u"connected"_s);
	QTest::qWait(QuietMs);
	QVERIFY(w2.dialog().isEmpty());
}

void TestWorkspace::updateApplyingSavesViewSnapshotSilentlyAndRestoresOnNextStartup()
{
	QTemporaryDir stateDir;
	QVERIFY(stateDir.isValid());
	const QByteArray prevStateDir = qgetenv("REF_STATE_DIR");
	qputenv("REF_STATE_DIR", stateDir.path().toUtf8());
	const auto restoreEnv = qScopeGuard([&prevStateDir] {
		if(prevStateDir.isEmpty())
		{
			qunsetenv("REF_STATE_DIR");
		}
		else
		{
			qputenv("REF_STATE_DIR", prevStateDir);
		}
	});

	FakeBackend fake;
	StubServer stub(fake);
	stub.add(u"ses_a"_s, 1);
	stub.add(u"ses_b"_s, 2);

	refgui::cli::LaunchOptions opts;
	opts.directory = u"/work"_s;
	opts.source = Backend::Mode::Remote{{fake.url(), u"tok"_s}};
	opts.start = {.kind = refgui::cli::SessionStart::Kind::Attach, .sessionId = u"ses_a"_s};

	{
		Workspace w1(opts, stateDir.filePath(u"gui.json"_s));
		w1.setQuitOnUpdateApplying(false);
		QTRY_COMPARE(w1.currentId(), u"ses_a"_s);
		w1.toggleSplit();
		QTRY_VERIFY(w1.isSplitView());
		w1.setFloatingMode(true);
		QVERIFY(w1.isFloatingMode());

		QSignalSpy quitSpy(&w1, &Workspace::updateApplyingQuitRequested);
		stub.pushUpdateApplying(u"0.24.0"_s, u"0.25.0"_s, true);
		QTRY_COMPARE(quitSpy.count(), 1);
		QVERIFY(w1.isUpdateApplying());
		QCOMPARE(quitSpy.first().at(0).toString(), u"0.24.0"_s);
		QCOMPARE(quitSpy.first().at(1).toString(), u"0.25.0"_s);
		QCOMPARE(quitSpy.first().at(2).toBool(), true);
	}

	const QDir dir(stateDir.path());
	const QStringList savedFiles = dir.entryList({u"gui-update-view-*.json"_s}, QDir::Files);
	QCOMPARE(savedFiles.size(), 1);

	// Relaunched window claims & deletes the snapshot and restores session, split view, and floating mode.
	refgui::cli::LaunchOptions relaunchOpts;
	relaunchOpts.directory = u"/work"_s;
	relaunchOpts.source = Backend::Mode::Remote{{fake.url(), u"tok"_s}};
	relaunchOpts.start = {.kind = refgui::cli::SessionStart::Kind::None};
	Workspace w2(relaunchOpts, stateDir.filePath(u"gui.json"_s));
	QTRY_COMPARE(w2.currentId(), u"ses_a"_s);
	QTRY_VERIFY(w2.isSplitView());
	QVERIFY(w2.isFloatingMode());
	QVERIFY(dir.entryList({u"gui-update-view-*.json"_s}, QDir::Files).isEmpty());

	// Expired snapshot (> 10 minutes old) is discarded and deleted without restoring.
	QFile expired(dir.filePath(u"gui-update-view-999999.json"_s));
	QVERIFY(expired.open(QIODevice::WriteOnly | QIODevice::Truncate));
	const QJsonObject stalePayload{{u"currentSessionId"_s, u"ses_b"_s},
	                               {u"splitView"_s, true},
	                               {u"floatingMode"_s, true},
	                               {u"timestamp"_s, QDateTime::currentMSecsSinceEpoch() - 15 * 60 * 1000}};
	expired.write(QJsonDocument(stalePayload).toJson(QJsonDocument::Compact));
	expired.close();

	Workspace w3(relaunchOpts, stateDir.filePath(u"gui.json"_s));
	QTRY_COMPARE(w3.connectionState(), u"connected"_s);
	QTest::qWait(settleMs);
	QVERIFY(w3.currentId().isEmpty());
	QVERIFY(!w3.isSplitView());
	QVERIFY(!w3.isFloatingMode());
	QVERIFY(dir.entryList({u"gui-update-view-*.json"_s}, QDir::Files).isEmpty());
}

void TestWorkspace::checkUpdateCatalogCachingAndLegacyFallback()
{
	const QJsonObject stableStatus{{u"current_version"_s, u"0.24.0"_s},
	                               {u"is_release_build"_s, true},
	                               {u"has_update"_s, true},
	                               {u"latest_version"_s, u"0.25.0-rc.1"_s},
	                               {u"latest_tag"_s, u"v0.25.0-rc.1"_s},
	                               {u"can_apply_update"_s, true},
	                               {u"phase"_s, u"idle"_s},
	                               {u"downloaded_bytes"_s, 0}};
	const QJsonObject relPre{{u"tag"_s, u"v0.25.0-rc.1"_s},
	                         {u"name"_s, u"v0.25.0-rc.1"_s},
	                         {u"published_at"_s, u"2026-12-01T10:00:00Z"_s},
	                         {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.25.0-rc.1"_s},
	                         {u"prerelease"_s, true},
	                         {u"is_current"_s, false},
	                         {u"has_matching_asset"_s, true}};
	const QJsonObject rel24{{u"tag"_s, u"v0.24.0"_s},
	                        {u"name"_s, u"v0.24.0"_s},
	                        {u"published_at"_s, u"2026-11-20T10:00:00Z"_s},
	                        {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.24.0"_s},
	                        {u"prerelease"_s, false},
	                        {u"is_current"_s, true},
	                        {u"has_matching_asset"_s, true}};
	const QJsonObject preCatalog{{u"releases"_s, QJsonArray{relPre, rel24}},
	                             {u"page"_s, 1},
	                             {u"has_more"_s, false},
	                             {u"include_prerelease"_s, true}};
	const QJsonObject stableCatalog{{u"releases"_s, QJsonArray{rel24}},
	                                {u"page"_s, 1},
	                                {u"has_more"_s, false},
	                                {u"include_prerelease"_s, false}};

	Fixture f(refgui::proto::ProtocolVersion, false, {}, [&](StubServer& stub) {
		stub.setUpdateStatus(stableStatus);
		stub.setCheckUpdateCatalog(preCatalog);
		stub.setReleasesCatalog({relPre, rel24});
	});
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.24.0"_s);

	// 1) Settings checkUpdate with catalog populates cache, syncs server includePrerelease, and avoids list_releases on prepareUpdateDialog/loadReleases.
	QSignalSpy releasesSpy(f.workspace.get(), &Workspace::releasesChanged);
	f.workspace->checkForUpdates(true);
	QTRY_VERIFY(!f.workspace->updateChecking());
	QCOMPARE(f.workspace->releases().size(), 2);
	QCOMPARE(f.workspace->releases().at(0).toMap().value(u"tag"_s).toString(), u"v0.25.0-rc.1"_s);
	QVERIFY(f.workspace->releasesIncludePrerelease());
	QCOMPARE(releasesSpy.count(), 1);
	QCOMPARE(f.stub.requests(u"list_releases"_s).size(), 0);

	f.workspace->prepareUpdateDialog();
	QVERIFY(f.workspace->releasesIncludePrerelease()); // preserved because catalog is already loaded
	f.workspace->loadReleases(false);
	QCOMPARE(f.stub.requests(u"list_releases"_s).size(), 0);

	// 2) Checking inside open UpdateDialog consumes catalog directly without issuing list_releases.
	f.workspace->openDialog(u"update"_s);
	f.stub.setCheckUpdateCatalog(stableCatalog);
	f.workspace->checkForUpdatesWithPrerelease(true, false);
	QTRY_VERIFY(!f.workspace->updateChecking());
	QCOMPARE(f.workspace->releases().size(), 1);
	QVERIFY(!f.workspace->releasesIncludePrerelease());
	QCOMPARE(f.stub.requests(u"list_releases"_s).size(), 0);

	// 3) Error status without catalog does NOT trigger fallback list_releases even while UpdateDialog is open.
	f.stub.setCheckUpdateCatalog(std::nullopt);
	QJsonObject errStatus = stableStatus;
	errStatus[u"phase"_s] = u"error"_s;
	errStatus[u"error"_s] = u"Rate limited"_s;
	f.stub.setCheckUpdateStatus(errStatus);
	f.workspace->checkForUpdatesWithPrerelease(true, false);
	QTRY_VERIFY(!f.workspace->updateChecking());
	QCOMPARE(f.workspace->updateStatus().value(u"error"_s).toString(), u"Rate limited"_s);
	QCOMPARE(f.stub.requests(u"list_releases"_s).size(), 0);
	// Existing catalog cache is preserved on error; reopening UpdateDialog does not issue list_releases.
	f.workspace->closeDialog();
	f.workspace->prepareUpdateDialog();
	f.workspace->loadReleases(false);
	QCOMPARE(f.stub.requests(u"list_releases"_s).size(), 0);
	f.workspace->openDialog(u"update"_s);

	// 4) Legacy server (no catalog, !isError) falls back to list_releases when UpdateDialog is open.
	f.stub.setCheckUpdateStatus(stableStatus);
	f.workspace->checkForUpdatesWithPrerelease(true, false);
	QTRY_VERIFY(!f.workspace->updateChecking());
	QTRY_COMPARE(f.stub.requests(u"list_releases"_s).size(), 1);
}

void TestWorkspace::checkUpdateDiscardsStaleCatalogWhenGenerationChanges()
{
	const QJsonObject initialStatus{{u"current_version"_s, u"0.24.0"_s},
	                                {u"is_release_build"_s, true},
	                                {u"has_update"_s, false},
	                                {u"can_apply_update"_s, true},
	                                {u"phase"_s, u"idle"_s},
	                                {u"downloaded_bytes"_s, 0}};
	const QJsonObject availableStatus{{u"current_version"_s, u"0.24.0"_s},
	                                  {u"is_release_build"_s, true},
	                                  {u"has_update"_s, true},
	                                  {u"latest_version"_s, u"0.25.0-rc.1"_s},
	                                  {u"latest_tag"_s, u"v0.25.0-rc.1"_s},
	                                  {u"can_apply_update"_s, true},
	                                  {u"phase"_s, u"idle"_s},
	                                  {u"downloaded_bytes"_s, 0}};
	const QJsonObject relPre{{u"tag"_s, u"v0.25.0-rc.1"_s},
	                         {u"name"_s, u"v0.25.0-rc.1"_s},
	                         {u"published_at"_s, u"2026-12-01T10:00:00Z"_s},
	                         {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.25.0-rc.1"_s},
	                         {u"prerelease"_s, true},
	                         {u"is_current"_s, false},
	                         {u"has_matching_asset"_s, true}};
	const QJsonObject rel24{{u"tag"_s, u"v0.24.0"_s},
	                        {u"name"_s, u"v0.24.0"_s},
	                        {u"published_at"_s, u"2026-11-20T10:00:00Z"_s},
	                        {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.24.0"_s},
	                        {u"prerelease"_s, false},
	                        {u"is_current"_s, true},
	                        {u"has_matching_asset"_s, true}};
	const QJsonObject preCatalog{{u"releases"_s, QJsonArray{relPre, rel24}},
	                             {u"page"_s, 1},
	                             {u"has_more"_s, false},
	                             {u"include_prerelease"_s, true}};

	Fixture f(refgui::proto::ProtocolVersion, false, {}, [&](StubServer& stub) {
		stub.setUpdateStatus(initialStatus);
		stub.setCheckUpdateStatus(availableStatus);
		stub.setCheckUpdateCatalog(preCatalog);
		stub.setReleasesCatalog({relPre, rel24});
	});
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.24.0"_s);

	// 1) Switching prerelease toggle while checkUpdate is in flight discards late catalog while still applying status.
	f.stub.holdCheckUpdate(true);
	f.workspace->setReleasesIncludePrerelease(true);
	QTRY_VERIFY(f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(f.workspace->releases().size(), 2);
	f.workspace->checkForUpdatesWithPrerelease(true, true);
	QTRY_COMPARE(f.stub.heldCheckUpdates().size(), 1);
	const QJsonObject heldFirst = f.stub.heldCheckUpdates().first();
	f.stub.clearHeldCheckUpdates();

	f.workspace->setReleasesIncludePrerelease(false);
	QTRY_VERIFY(!f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(f.workspace->releases().size(), 1);
	QCOMPARE(f.workspace->releases().at(0).toMap().value(u"tag"_s).toString(), u"v0.24.0"_s);

	f.stub.holdCheckUpdate(false);
	f.stub.respondCheckUpdate(heldFirst);
	QTRY_VERIFY(!f.workspace->updateChecking());
	QVERIFY(!f.workspace->releasesIncludePrerelease());
	QCOMPARE(f.workspace->releases().size(), 1);
	QCOMPARE(f.workspace->releases().at(0).toMap().value(u"tag"_s).toString(), u"v0.24.0"_s);
	QVERIFY(f.workspace->hasUpdate());
	QCOMPARE(f.workspace->updateStatus().value(u"latestVersion"_s).toString(), u"0.25.0-rc.1"_s);

	// 2) Resetting releases cache (reloadConfig) while checkUpdate is in flight discards late catalog without repopulating cache.
	f.stub.holdCheckUpdate(true);
	QJsonObject secondStatus = availableStatus;
	secondStatus[u"latest_version"_s] = u"0.25.1"_s;
	f.stub.setCheckUpdateStatus(secondStatus);
	f.workspace->checkForUpdates(true);
	QTRY_COMPARE(f.stub.heldCheckUpdates().size(), 1);
	const QJsonObject heldSecond = f.stub.heldCheckUpdates().first();
	f.stub.clearHeldCheckUpdates();

	const qsizetype reloadCountBefore = f.stub.requests(u"reload_config"_s).size();
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.stub.requests(u"reload_config"_s).size(), reloadCountBefore + 1);
	QTRY_VERIFY(f.workspace->releases().isEmpty());

	f.stub.holdCheckUpdate(false);
	f.stub.respondCheckUpdate(heldSecond);
	QTRY_VERIFY(!f.workspace->updateChecking());
	QVERIFY(f.workspace->releases().isEmpty());
	QCOMPARE(f.workspace->updateStatus().value(u"latestVersion"_s).toString(), u"0.25.1"_s);
	const qsizetype listCountBefore = f.stub.requests(u"list_releases"_s).size();
	f.workspace->loadReleases(false);
	QTRY_COMPARE(f.stub.requests(u"list_releases"_s).size(), listCountBefore + 1);
	QTRY_COMPARE(f.workspace->releases().size(), 1);
}

void TestWorkspace::observerModeLocksSplitViewSkipsDisallowedRpcsAndResetsOnSwitch()
{
	QTemporaryDir dir;
	FakeBackend roFake;
	StubServer roStub(roFake);
	FakeBackend rwFake;
	StubServer rwStub(rwFake);
	rwStub.add(u"ses_rw"_s, 10);
	roStub.setReadOnly(true);
	roStub.add(u"ses_a"_s, 1);
	roStub.add(u"ses_b"_s, 2);
	roStub.addHistory(u"ses_hist"_s, 0);
	QJsonObject infoA = roStub.info(u"ses_a"_s);
	roStub.setMessages(u"ses_a"_s, {QJsonObject{{u"id"_s, u"u1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1}, {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Hello"_s}, {u"time"_s, 1}}}}}});

	refgui::cli::LaunchOptions options;
	options.directory = u"/work"_s;
	options.source = Backend::Mode::Remote{{roFake.url(), u"observer-tok"_s}};
	options.start = {.kind = refgui::cli::SessionStart::Kind::Attach, .sessionId = u"ses_a"_s};
	Workspace ws(options, dir.filePath(u"gui.json"_s));
	Workspace::setInstance(&ws);
	const auto cleanup = qScopeGuard([] { Workspace::setInstance(nullptr); });
	ws.settings()->setSidebarRunningOrder({u"ses_b"_s, u"ses_a"_s});

	QTRY_VERIFY(ws.isReadOnly());
	QTRY_VERIFY(ws.isSplitView());
	QVERIFY(!ws.isFloatingMode());
	QVERIFY(ws.current() == nullptr);
	QTRY_COMPARE(ws.tiles()->rowCount(), 2);
	QTRY_VERIFY(ws.findSession(u"ses_a"_s) != nullptr && ws.findSession(u"ses_b"_s) != nullptr);
	QTRY_VERIFY(ws.findSession(u"ses_a"_s)->isAttached());
	QVERIFY(!ws.findSession(u"ses_a"_s)->isForeground());
	QVERIFY(!ws.canRestartBackend());
	QVERIFY(!ws.historyLoaded());
	QCOMPARE(ws.history()->rowCount(), 0);
	QCOMPARE(ws.sessionChoices()->rowCount(), 2); // live only, no history
	QVERIFY(!ws.knownSessions().value(u"ids"_s).toMap().contains(u"ses_hist"_s));
	QVERIFY(ws.knownSessions().value(u"ids"_s).toMap().value(u"ses_a"_s).toBool());

	QTest::qWait(QuietMs);
	const QStringList allowedOps{u"hello"_s, u"list_sessions"_s, u"watch_all"_s, u"attach"_s, u"detach"_s};
	for(const QString& op : roStub.ops())
	{
		QVERIFY2(allowedOps.contains(op), qPrintable(u"Disallowed op sent in observer mode: "_s + op));
	}
	for(const QJsonObject& attachReq : roStub.requests(u"attach"_s))
	{
		QCOMPARE(attachReq.value(u"foreground"_s).toBool(), false);
	}
	QVERIFY(roStub.requests(u"get_config"_s).isEmpty());
	QVERIFY(roStub.requests(u"mcp_status"_s).isEmpty());
	QVERIFY(roStub.requests(u"list_groups"_s).isEmpty());
	QVERIFY(roStub.requests(u"list_history"_s).isEmpty());
	QVERIFY(roStub.requests(u"get_update_status"_s).isEmpty());
	QVERIFY(roStub.requests(u"resolve_sessions"_s).isEmpty());

	// Live session with attached: 1 broadcast still stays in tiles for observer.
	infoA[u"attached"_s] = 1;
	roFake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{infoA, roStub.info(u"ses_b"_s)}}});
	QTest::qWait(settleMs);
	QCOMPARE(ws.tiles()->rowCount(), 2);
	// Sidebar running order is NOT mutated in observer mode.
	QCOMPARE(ws.settings()->sidebarRunningOrder(), (QStringList{u"ses_b"_s, u"ses_a"_s}));

	// Locked split view, floating disabled, dialogs restricted, write ops skipped.
	const qsizetype reqCountBefore = roFake.requests().size();
	ws.toggleSplit();
	QVERIFY(ws.isSplitView());
	ws.setFloatingMode(true);
	QVERIFY(!ws.isFloatingMode());
	ws.openDialog(u"config"_s);
	QVERIFY(ws.dialog().isEmpty());
	ws.openDialog(u"sessions"_s);
	QVERIFY(ws.dialog().isEmpty());
	ws.openDialog(u"sessions"_s, {{u"mode"_s, u"close"_s}});
	QVERIFY(ws.dialog().isEmpty());
	ws.openDialog(u"help"_s);
	QVERIFY(ws.dialog().isEmpty());
	ws.openDialog(u"settings"_s);
	QVERIFY(ws.dialog().isEmpty());
	ws.openDialog(u"palette"_s);
	QVERIFY(ws.dialog().isEmpty());
	ws.openDialog(u"backend"_s);
	QCOMPARE(ws.dialog(), u"backend"_s);
	ws.closeDialog();
	ws.requestSessionResolution(u"missing-peer"_s);
	ws.setHistorySearch(u"abc"_s);
	ws.renameSession(u"ses_a"_s, u"new-name"_s);
	ws.setSessionPinned(u"ses_a"_s, true);
	ws.closeSession(u"ses_a"_s);
	ws.refreshMcp();
	ws.reloadConfig();
	ws.checkForUpdates(true);
	QTest::qWait(QuietMs);
	QCOMPARE(roFake.requests().size(), reqCountBefore);

	// Zooming a tile keeps split view and uses foreground=false; removing zoomed tile clears zoom back to grid.
	ws.openSession(u"ses_a"_s);
	QCOMPARE(ws.focusedTileId(), u"ses_a"_s);
	ws.zoomTile(u"ses_a"_s);
	QTRY_COMPARE(ws.zoomedId(), u"ses_a"_s);
	QVERIFY(ws.isSplitView());
	QCOMPARE(roStub.requests(u"attach"_s).last().value(u"foreground"_s).toBool(), false);
	roStub.remove(u"ses_a"_s);
	QTRY_VERIFY(ws.zoomedId().isEmpty());
	QVERIFY(ws.isSplitView());
	QTRY_COMPARE(ws.tiles()->rowCount(), 1);
	// Observer sidebarRunningOrder still untouched even after ses_a closed.
	QCOMPARE(ws.settings()->sidebarRunningOrder(), (QStringList{u"ses_b"_s, u"ses_a"_s}));

	for(const QString& op : roStub.ops())
	{
		QVERIFY2(allowedOps.contains(op), qPrintable(u"Disallowed op sent in observer mode: "_s + op));
	}

	// Switching to a normal (read-write) backend resets readOnly and loads config/history/updates.
	QVERIFY(ws.switchBackend(rwFake.url().toString(), u"rw-tok"_s, false));
	QTRY_VERIFY(!ws.isReadOnly());
	QVERIFY(!ws.isSplitView());
	QTRY_VERIFY(!rwStub.requests(u"get_config"_s).isEmpty());
	QTRY_VERIFY(ws.historyLoaded());
}

void TestWorkspace::goalCommandManagesGoalAndSendsSetGoalRpc()
{
	Fixture f;
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);
	auto* commands = f.workspace->commands();

	QVERIFY(commands->runSlash(u"/goal"_s));
	QTRY_VERIFY(!toasts.isEmpty());
	QCOMPARE(toasts.last().at(1).toString(), u"No goal is set for this session."_s);

	QVERIFY(commands->runSlash(u"/goal text Keep parser clean"_s));
	QTRY_COMPARE(f.stub.requests(u"set_goal"_s).size(), 1);
	QCOMPARE(f.stub.requests(u"set_goal"_s).last().value(u"goal"_s).toObject().value(u"text"_s).toString(), u"Keep parser clean"_s);
	QTRY_VERIFY(toasts.last().at(1).toString().contains(u"Goal:\nText: Keep parser clean\nFiles: (none)"_s));

	// Unclosed quote is rejected without sending an RPC.
	QVERIFY(commands->runSlash(u"/goal add \"docs/unclosed"_s));
	QTRY_COMPARE(toasts.last().at(0).toString(), u"warn"_s);
	QVERIFY(toasts.last().at(1).toString().contains(u"Unclosed quote"_s));
	QCOMPARE(f.stub.requests(u"set_goal"_s).size(), 1);

	// Escaped quote inside double quotes is unescaped properly.
	QVERIFY(commands->runSlash(u"/goal add src/a.rs \"docs/my notes.md\" src/a.rs \"docs/a\\\"b.md\""_s));
	QTRY_COMPARE(f.stub.requests(u"set_goal"_s).size(), 2);
	QCOMPARE(f.stub.requests(u"set_goal"_s).last().value(u"goal"_s).toObject().value(u"files"_s).toVariant().toStringList(),
	         (QStringList{u"src/a.rs"_s, u"docs/my notes.md"_s, u"docs/a\"b.md"_s}));
	QTRY_VERIFY(toasts.last().at(1).toString().contains(u"- docs/a\"b.md"_s));
	// Multi-token remove is all-or-nothing when any token is missing.
	QVERIFY(commands->runSlash(u"/goal rm a.rs missing.rs"_s));
	QTRY_COMPARE(toasts.last().at(0).toString(), u"warn"_s);
	QVERIFY(toasts.last().at(1).toString().contains(u"missing.rs"_s));
	QCOMPARE(f.stub.requests(u"set_goal"_s).size(), 2);

	// Normalized path (backslash + trailing slash) removes cleanly.
	QVERIFY(commands->runSlash(u"/goal rm src\\\\a.rs/ \"docs/a\\\"b.md\""_s));
	QTRY_COMPARE(f.stub.requests(u"set_goal"_s).size(), 3);
	QCOMPARE(f.stub.requests(u"set_goal"_s).last().value(u"goal"_s).toObject().value(u"files"_s).toVariant().toStringList(),
	         (QStringList{u"docs/my notes.md"_s}));
	QTRY_VERIFY(toasts.last().at(1).toString().contains(u"- docs/my notes.md"_s));

	QVERIFY(commands->runSlash(u"/goal files pkg/a/spec.md pkg/b/spec.md"_s));
	QTRY_COMPARE(f.stub.requests(u"set_goal"_s).size(), 4);
	QCOMPARE(f.stub.requests(u"set_goal"_s).last().value(u"goal"_s).toObject().value(u"files"_s).toVariant().toStringList(),
	         (QStringList{u"pkg/a/spec.md"_s, u"pkg/b/spec.md"_s}));
	QTRY_VERIFY(toasts.last().at(1).toString().contains(u"- pkg/b/spec.md"_s));
	// Ambiguous basename fails without partial removal and lists matches.
	QVERIFY(commands->runSlash(u"/goal rm spec.md"_s));
	QTRY_COMPARE(toasts.last().at(0).toString(), u"warn"_s);
	QVERIFY(toasts.last().at(1).toString().contains(u"ambiguous"_s));
	QVERIFY(toasts.last().at(1).toString().contains(u"pkg/a/spec.md"_s));
	QCOMPARE(f.stub.requests(u"set_goal"_s).size(), 4);

	// Unique path suffix removes the right candidate.
	QVERIFY(commands->runSlash(u"/goal rm a/spec.md"_s));
	QTRY_COMPARE(f.stub.requests(u"set_goal"_s).size(), 5);
	QCOMPARE(f.stub.requests(u"set_goal"_s).last().value(u"goal"_s).toObject().value(u"files"_s).toVariant().toStringList(),
	         (QStringList{u"pkg/b/spec.md"_s}));
	QTRY_VERIFY(toasts.last().at(1).toString().contains(u"- pkg/b/spec.md"_s));
	QVERIFY(commands->runSlash(u"/goal clear text"_s));
	QTRY_COMPARE(f.stub.requests(u"set_goal"_s).size(), 6);
	QVERIFY(!f.stub.requests(u"set_goal"_s).last().value(u"goal"_s).toObject().contains(u"text"_s));
	QCOMPARE(f.stub.requests(u"set_goal"_s).last().value(u"goal"_s).toObject().value(u"files"_s).toVariant().toStringList(),
	         (QStringList{u"pkg/b/spec.md"_s}));
	QTRY_COMPARE(toasts.last().at(1).toString(), u"Goal text cleared."_s);

	QVERIFY(commands->runSlash(u"/goal clear"_s));
	QTRY_COMPARE(f.stub.requests(u"set_goal"_s).size(), 7);
	QVERIFY(!f.stub.requests(u"set_goal"_s).last().contains(u"goal"_s));
	QTRY_COMPARE(toasts.last().at(1).toString(), u"Goal cleared."_s);
}

void TestWorkspace::startupGoalIsSentOnceOnAttachAndCreate()
{
	// 1) Attach: goal update sent only on the initial attach, never on subsequent switch.
	{
		QTemporaryDir dir;
		FakeBackend fake;
		StubServer stub(fake);
		stub.add(u"ses_a"_s, 1);
		stub.add(u"ses_b"_s, 2);
		refgui::cli::LaunchOptions opts;
		opts.directory = dir.path();
		opts.source = refgui::client::Backend::Mode::Remote{refgui::client::Endpoint{fake.url(), u"tok"_s}};
		opts.start = {.kind = refgui::cli::SessionStart::Kind::Attach, .sessionId = u"ses_a"_s};
		opts.goalText = u"Initial goal"_s;
		opts.goalFiles = {u"/tmp/spec.md"_s};
		Workspace ws(opts, dir.filePath(u"gui.json"_s));
		QTRY_COMPARE(ws.currentId(), u"ses_a"_s);
		QCOMPARE(stub.requests(u"attach"_s).size(), 1);
		QCOMPARE(stub.requests(u"attach"_s).first().value(u"goal"_s).toObject().value(u"text"_s).toString(), u"Initial goal"_s);
		QCOMPARE(stub.requests(u"attach"_s).first().value(u"goal"_s).toObject().value(u"files"_s).toVariant().toStringList(), (QStringList{u"/tmp/spec.md"_s}));

		ws.openSession(u"ses_b"_s);
		QTRY_COMPARE(ws.currentId(), u"ses_b"_s);
		QCOMPARE(stub.requests(u"attach"_s).size(), 2);
		QVERIFY(!stub.requests(u"attach"_s).last().contains(u"goal"_s));
	}
	// 2) Continue with no history: goal sent on create_session, not repeated on attach.
	{
		QTemporaryDir dir;
		FakeBackend fake;
		StubServer stub(fake);
		refgui::cli::LaunchOptions opts;
		opts.directory = dir.path();
		opts.source = refgui::client::Backend::Mode::Remote{refgui::client::Endpoint{fake.url(), u"tok"_s}};
		opts.start = {.kind = refgui::cli::SessionStart::Kind::Continue};
		opts.goalText = u"Created goal"_s;
		Workspace ws(opts, dir.filePath(u"gui.json"_s));
		QTRY_VERIFY(!ws.currentId().isEmpty());
		QCOMPARE(stub.requests(u"create_session"_s).size(), 1);
		QCOMPARE(stub.requests(u"create_session"_s).first().value(u"goal"_s).toObject().value(u"text"_s).toString(), u"Created goal"_s);
		QCOMPARE(stub.requests(u"attach"_s).size(), 1);
		QVERIFY(!stub.requests(u"attach"_s).first().contains(u"goal"_s));
	}
}

// The backend stopped with ses_a and ses_b open and offers both back. Until the answer the views
// stay as they are: nothing is attached again and nothing is closed.
void TestWorkspace::anOfferedSessionStaysOpenUntilRestored()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QSignalSpy dropped(f.workspace.get(), &Workspace::sessionDropped);
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();

	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true), f.stub.candidate(u"ses_b"_s, false)}, u"ses_a"_s);

	QCOMPARE(dropped.count(), 0);
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	QVERIFY(f.workspace->session(u"ses_a"_s) != nullptr);
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attaches);
	QCOMPARE(f.workspace->restoreOffer().size(), 2);
	QCOMPARE(f.workspace->restoreOffer().first().toMap().value(u"name"_s).toString(), u"Title ses_a"_s);
	QVERIFY(f.workspace->restoreOffer().first().toMap().value(u"interrupted"_s).toBool());

	f.workspace->answerRestore(true);

	QTRY_COMPARE(f.stub.requests(u"attach"_s).size(), attaches + 1); // ses_b, the attached one; ses_a stays as it was
	QCOMPARE(f.stub.requests(u"attach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	QTRY_VERIFY(!f.workspace->isRestoreBusy());
	QVERIFY(f.workspace->restoreOffer().isEmpty());
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s); // the viewed ses_a does not replace the session in front
	QCOMPARE(dropped.count(), 0);
}

// Ignored, the offered sessions are closed after all: their views go, the sessions stay in history.
void TestWorkspace::ignoredOfferedSessionsAreClosedAfterAll()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QSignalSpy dropped(f.workspace.get(), &Workspace::sessionDropped);
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();

	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true), f.stub.candidate(u"ses_b"_s, false)}, u"ses_a"_s);
	QCOMPARE(dropped.count(), 0);

	f.workspace->answerRestore(false);

	QTRY_VERIFY(f.workspace->current() == nullptr);
	QVERIFY(f.workspace->session(u"ses_a"_s) == nullptr);
	QVERIFY(f.workspace->session(u"ses_b"_s) == nullptr);
	QTRY_VERIFY(!f.workspace->isRestoreBusy());
	QVERIFY(f.workspace->restoreOffer().isEmpty());
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attaches); // nothing was attached again
	QCOMPARE(dropped.count(), 2);
}

// Sessions the backend cannot restore are named in an error toast; the others come back.
void TestWorkspace::failedRestoresAreAnErrorToast()
{
	Fixture f;
	const QJsonObject gone{{u"info"_s, sessionInfoJson(u"ses_gone"_s, {.name = u"gone"_s})}, {u"interrupted"_s, false}};
	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true), gone}, u"ses_a"_s);
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTest::qWait(settleMs); // a toast of the reconnect would not be the one asked for
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	f.workspace->answerRestore(true);

	QTRY_COMPARE(toasts.count(), 1);
	QCOMPARE(toasts.last().at(0).toString(), u"error"_s);
	QCOMPARE(toasts.last().at(1).toString(), u"1 session(s) could not be restored: gone: no such session"_s);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);
	QTRY_VERIFY(!f.workspace->isRestoreBusy());
	QVERIFY(f.workspace->restoreOffer().isEmpty());
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
}

// A window without a session of its own opens the one some front end had in front once the answer
// brought it back.
void TestWorkspace::theViewedSessionIsOpenedAfterRestoreWhenNothingIsCurrent()
{
	QTemporaryDir dir;
	FakeBackend fake;
	StubServer stub(fake);
	stub.addHistory(u"ses_v"_s, 1);
	refgui::cli::LaunchOptions options;
	options.directory = u"/work"_s;
	options.source = Backend::Mode::Remote{{fake.url(), u"token"_s}};
	options.start = {.kind = refgui::cli::SessionStart::Kind::None};
	Workspace workspace(options, dir.filePath(u"gui.json"_s));
	QTRY_COMPARE(workspace.connectionState(), u"connected"_s);
	QTRY_VERIFY(workspace.historyLoaded()); // the requests of the connection are done: a failure of one would be a toast
	QSignalSpy toasts(&workspace, &Workspace::toastRequested);

	stub.offerRestore({stub.candidate(u"ses_v"_s, true)}, u"ses_v"_s);
	fake.socket()->close();

	QTRY_COMPARE_WITH_TIMEOUT(workspace.restoreOffer().size(), 1, ReconnectTimeoutMs);
	QTest::qWait(settleMs);
	QVERIFY(workspace.current() == nullptr);

	workspace.answerRestore(true);

	QTRY_COMPARE(workspace.currentId(), u"ses_v"_s);
	QTRY_VERIFY(!workspace.isRestoreBusy());
	QVERIFY(workspace.restoreOffer().isEmpty());
	QCOMPARE(stub.requests(u"attach"_s).size(), 1);
	QCOMPARE(toasts.count(), 0);
}

// A prompt in a deferred view attaches the session first, as in the TUI: the backend does not have
// it live, and attaching it drops the offer, which closes the other offered views.
void TestWorkspace::aPromptInADeferredViewAttachesTheSessionFirst()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QSignalSpy dropped(f.workspace.get(), &Workspace::sessionDropped);
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();

	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true), f.stub.candidate(u"ses_b"_s, false)}, u"ses_a"_s);

	f.workspace->current()->send(u"Hi"_s);

	QTRY_COMPARE(f.stub.requests(u"prompt"_s).size(), 1);
	QTRY_COMPARE(f.stub.requests(u"attach"_s).size(), attaches + 1);
	QVERIFY(f.stub.ops().lastIndexOf(u"attach"_s) < f.stub.ops().lastIndexOf(u"prompt"_s));
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1); // ses_b is live again, ses_a stays in history
	QTRY_VERIFY(f.workspace->session(u"ses_a"_s) == nullptr);
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	QVERIFY(f.workspace->restoreOffer().isEmpty());
	QCOMPARE(dropped.count(), 1);
}

// Changing the model of a deferred session attaches it first as well, which ends the offer.
void TestWorkspace::aSettingOfADeferredSessionAttachesItFirst()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();

	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true), f.stub.candidate(u"ses_b"_s, false)});
	QTest::qWait(settleMs);

	f.workspace->setModel(u"ses_b"_s, u"p"_s, u"m2"_s);

	QTRY_COMPARE(f.stub.requests(u"set_model"_s).size(), 1);
	QTRY_COMPARE(f.stub.requests(u"attach"_s).size(), attaches + 1);
	QVERIFY(f.stub.ops().lastIndexOf(u"attach"_s) < f.stub.ops().lastIndexOf(u"set_model"_s));
	QTRY_COMPARE(f.stub.info(u"ses_b"_s).value(u"model"_s).toObject().value(u"model"_s).toString(), u"m2"_s);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);
	QTRY_VERIFY(f.workspace->session(u"ses_a"_s) == nullptr);
	QVERIFY(f.workspace->restoreOffer().isEmpty());
	QTest::qWait(settleMs); // the answer, were it a failure, would be a toast
	QCOMPARE(toasts.count(), 0);
}

// Closing a deferred session attaches it first too: the backend closes only a live one.
void TestWorkspace::closingADeferredSessionAttachesItFirst()
{
	Fixture f;
	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true)});
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	f.workspace->closeSession(u"ses_a"_s);

	QTRY_COMPARE(f.stub.requests(u"close"_s).size(), 1);
	QTRY_COMPARE(f.stub.requests(u"attach"_s).size(), attaches + 1);
	QVERIFY(f.stub.ops().lastIndexOf(u"attach"_s) < f.stub.ops().lastIndexOf(u"close"_s));
	QTRY_VERIFY(f.workspace->current() == nullptr);
	QVERIFY(f.workspace->restoreOffer().isEmpty());
	QTest::qWait(settleMs);
	QCOMPARE(toasts.count(), 0);
}

// Opening a deferred session that is not in front attaches it, as from the history: the view takes
// the restored conversation and the offer ends.
void TestWorkspace::openingADeferredSessionAttachesItAndEndsTheOffer()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true), f.stub.candidate(u"ses_b"_s, false)});
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();
	QSignalSpy dropped(f.workspace.get(), &Workspace::sessionDropped);
	const QJsonObject helloPart{{u"type"_s, u"text"_s}, {u"text"_s, u"Hello"_s}, {u"time"_s, 1}};
	const QJsonObject hello{{u"id"_s, u"u1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1}, {u"parts"_s, QJsonArray{helloPart}}};
	f.stub.setMessages(u"ses_a"_s, {hello});

	f.workspace->openSession(u"ses_a"_s);

	QTRY_COMPARE(f.stub.requests(u"attach"_s).size(), attaches + 1);
	QTRY_COMPARE(f.workspace->current()->totalMessages(), 1);
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTRY_VERIFY(f.workspace->restoreOffer().isEmpty());
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s) == nullptr); // the offer is gone, and ses_b was not restored
	QCOMPARE(dropped.count(), 1);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);
}

// Another front end answered the offer while the window was disconnected, so Hello has none: the
// views stay, and the attached one attaches again once the live list has the session.
void TestWorkspace::anOfferAnsweredElsewhereKeepsTheViewsAndAttachesTheLiveOnes()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QSignalSpy dropped(f.workspace.get(), &Workspace::sessionDropped);
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();

	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true), f.stub.candidate(u"ses_b"_s, false)}, u"ses_a"_s);
	f.reconnectAnsweredElsewhere({u"ses_a"_s, u"ses_b"_s});

	QVERIFY(f.workspace->restoreOffer().isEmpty());
	QTRY_COMPARE(f.stub.requests(u"attach"_s).size(), attaches + 1); // ses_b, the attached one; ses_a stays as it was
	QCOMPARE(f.stub.requests(u"attach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);
	QVERIFY(f.workspace->session(u"ses_a"_s) != nullptr);
	QVERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QVERIFY(!f.workspace->session(u"ses_b"_s)->isReattachDeferred());
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	QCOMPARE(dropped.count(), 0);
}

// Ignored by the other front end: nothing came back, so the views go, and nothing is attached on
// the way, which would load the sessions as they are.
void TestWorkspace::anOfferIgnoredElsewhereClosesTheViewsWithoutAttaching()
{
	Fixture f(refgui::proto::ProtocolVersion, true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QSignalSpy dropped(f.workspace.get(), &Workspace::sessionDropped);
	const qsizetype attaches = f.stub.requests(u"attach"_s).size();

	f.reconnectWithOffer({f.stub.candidate(u"ses_a"_s, true), f.stub.candidate(u"ses_b"_s, false)}, u"ses_a"_s);
	f.reconnectAnsweredElsewhere({});

	QVERIFY(f.workspace->restoreOffer().isEmpty());
	QTRY_VERIFY(f.workspace->current() == nullptr);
	QVERIFY(f.workspace->session(u"ses_a"_s) == nullptr);
	QVERIFY(f.workspace->session(u"ses_b"_s) == nullptr);
	QTRY_COMPARE(dropped.count(), 2);
	QTest::qWait(QuietMs);
	QCOMPARE(f.stub.requests(u"attach"_s).size(), attaches);
}

// In split view the restored sessions are tiles again by themselves; the one some front end had in
// front is not opened, which would only hide it as the current session.
void TestWorkspace::theViewedSessionIsNotOpenedInFrontInSplitView()
{
	QTemporaryDir dir;
	FakeBackend fake;
	StubServer stub(fake);
	stub.addHistory(u"ses_v"_s, 1);
	refgui::cli::LaunchOptions options;
	options.directory = u"/work"_s;
	options.source = Backend::Mode::Remote{{fake.url(), u"token"_s}};
	options.start = {.kind = refgui::cli::SessionStart::Kind::None};
	Workspace workspace(options, dir.filePath(u"gui.json"_s));
	QTRY_COMPARE(workspace.connectionState(), u"connected"_s);
	workspace.toggleSplit();
	QTRY_VERIFY(workspace.isSplitView());
	QTest::qWait(settleMs); // watch_all is answered before the connection closes

	stub.offerRestore({stub.candidate(u"ses_v"_s, true)}, u"ses_v"_s);
	fake.socket()->close();

	QTRY_COMPARE_WITH_TIMEOUT(workspace.restoreOffer().size(), 1, ReconnectTimeoutMs);
	QTest::qWait(settleMs);
	QVERIFY(workspace.current() == nullptr);

	workspace.answerRestore(true);

	QTRY_VERIFY(!workspace.isRestoreBusy());
	QVERIFY(workspace.restoreOffer().isEmpty());
	QTRY_COMPARE(workspace.tiles()->rowCount(), 1); // a tile again, attached in the background
	QTRY_VERIFY(workspace.session(u"ses_v"_s) != nullptr && workspace.session(u"ses_v"_s)->isAttached());
	QCOMPARE(stub.requests(u"attach"_s).size(), 1);
	QVERIFY(!stub.requests(u"attach"_s).last().value(u"foreground"_s).toBool());
	QTest::qWait(settleMs);
	QVERIFY(workspace.current() == nullptr); // not opened in front
}

void TestWorkspace::switchingSessionsDoesNotRefetchHistory()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) {
		stub.addHistory(u"hist_1"_s, 10);
	});
	QTRY_VERIFY(f.workspace->historyLoaded());
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	const qsizetype historyCallsBefore = f.stub.requests(u"list_history"_s).size();

	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	f.workspace->openSession(u"ses_a"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTest::qWait(1200);
	QCOMPARE(f.stub.requests(u"list_history"_s).size(), historyCallsBefore);

	// Real HistoryChanged events still trigger a history refresh.
	f.stub.pushHistoryChanged();
	QTRY_VERIFY(f.stub.requests(u"list_history"_s).size() > historyCallsBefore);
}

void TestWorkspace::rapidSwitchDiscardsStaleAttachRepliesWithoutDetachingLatest()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) {
		stub.add(u"ses_c"_s, 3);
	});
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);
	QSignalSpy toasts(f.workspace.get(), &Workspace::toastRequested);

	// 1. Click away to ses_b then click back to current ses_a: stale B success & failure are discarded.
	f.stub.holdAttach(true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.stub.heldAttachCount(), 1);
	f.workspace->openSession(u"ses_a"_s); // clicking back to current cancels pending B
	const qsizetype detachesBeforeB = f.stub.requests(u"detach"_s).size();
	f.stub.releaseAttachAt(0);
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), detachesBeforeB + 1);
	QCOMPARE(f.stub.requests(u"detach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
	QVERIFY(!f.workspace->session(u"ses_b"_s)->isAttached());
	QCOMPARE(toasts.count(), 0);

	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.stub.heldAttachCount(), 1);
	f.workspace->openSession(u"ses_a"_s);
	const qsizetype detachesBeforeBFail = f.stub.requests(u"detach"_s).size();
	f.stub.failHeldAttachAt(0, u"transient error"_s);
	QTest::qWait(settleMs);
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
	QCOMPARE(f.stub.requests(u"detach"_s).size(), detachesBeforeBFail);
	QCOMPARE(toasts.count(), 0);
	f.stub.holdAttach(false);

	// 2. Switch to ses_c, then rapid A -> B -> A with reverse-order replies: newest A stays attached and intact.
	f.workspace->openSession(u"ses_c"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_c"_s);
	QTRY_VERIFY(!f.workspace->session(u"ses_a"_s)->isAttached());
	const QJsonObject newestMsg{{u"id"_s, u"m_new"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 2},
	                            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Newest A"_s}, {u"time"_s, 2}}}}};
	const QJsonObject staleMsg{{u"id"_s, u"m_old"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
	                           {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Stale A"_s}, {u"time"_s, 1}}}}};
	const QJsonObject extraMsg{{u"id"_s, u"m_extra"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 3},
	                           {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Extra"_s}, {u"time"_s, 3}}}}};
	f.stub.holdAttach(true);
	f.workspace->openSession(u"ses_a"_s); // held[0]: stale A#1
	f.workspace->openSession(u"ses_b"_s); // held[1]: stale B#2
	f.workspace->openSession(u"ses_a"_s); // held[2]: newest A#3
	QTRY_COMPARE(f.stub.heldAttachCount(), 3);
	const qsizetype detachesBeforeSwitchToA = f.stub.requests(u"detach"_s).size();
	f.stub.setMessages(u"ses_a"_s, {newestMsg});
	f.stub.releaseAttachAt(2); // newest A#3 arrives first
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTRY_VERIFY(f.workspace->session(u"ses_a"_s)->isAttached());
	QCOMPARE(f.workspace->session(u"ses_a"_s)->totalMessages(), 1);
	QTRY_VERIFY(!f.workspace->session(u"ses_c"_s)->isAttached());
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), detachesBeforeSwitchToA + 1);
	QCOMPARE(f.stub.requests(u"detach"_s).last().value(u"session_id"_s).toString(), u"ses_c"_s);

	const qsizetype detachesBeforeStale = f.stub.requests(u"detach"_s).size();
	f.stub.releaseAttachAt(1); // stale B#2 arrives second -> detached on server without adopting
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), detachesBeforeStale + 1);
	QCOMPARE(f.stub.requests(u"detach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);
	QVERIFY(!f.workspace->session(u"ses_b"_s)->isAttached());

	f.stub.setMessages(u"ses_a"_s, {staleMsg, extraMsg});
	const qsizetype detachesBeforeStaleA = f.stub.requests(u"detach"_s).size();
	f.stub.releaseAttachAt(0); // stale A#1 arrives last -> ignored, must NOT overwrite or detach newest A
	QTest::qWait(settleMs);
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
	QVERIFY(f.workspace->session(u"ses_a"_s)->isAttached());
	QCOMPARE(f.workspace->session(u"ses_a"_s)->totalMessages(), 1);
	QCOMPARE(f.stub.requests(u"detach"_s).size(), detachesBeforeStaleA);
	QCOMPARE(toasts.count(), 0);

	// 3. detachCurrent cancels an in-flight switch and cleans up its server subscription.
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.stub.heldAttachCount(), 1);
	const qsizetype detachesBeforeManual = f.stub.requests(u"detach"_s).size();
	f.workspace->detachCurrent();
	QTRY_VERIFY(f.workspace->current() == nullptr);
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), detachesBeforeManual + 1);
	const qsizetype detachesAfterManual = f.stub.requests(u"detach"_s).size();
	f.stub.releaseAttachAt(0);
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), detachesAfterManual + 1);
	QCOMPARE(f.stub.requests(u"detach"_s).last().value(u"session_id"_s).toString(), u"ses_b"_s);
	QVERIFY(f.workspace->current() == nullptr);
	QVERIFY(!f.workspace->session(u"ses_b"_s)->isAttached());
	QCOMPARE(toasts.count(), 0);
	f.stub.holdAttach(false);
}

void TestWorkspace::splitTilesTrackAttachedOnlyInfoEventsWithoutSessionsBroadcast()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) {
		stub.add(u"ses_c"_s, 3);
		stub.setAttached(u"ses_c"_s, 1); // initially open in another client; no ChatSession exists here
	});
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_b"_s}));
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QVERIFY(f.workspace->session(u"ses_c"_s) == nullptr);

	// Another client attaches ses_b: only an Info event arrives (no Sessions broadcast).
	f.stub.setAttached(u"ses_b"_s, 1);
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_b"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, f.stub.info(u"ses_b"_s)}}}});
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 0);
	QTRY_VERIFY(!f.workspace->session(u"ses_b"_s)->isAttached());

	// Another client releases ses_c (which has no ChatSession yet): Info event adds its tile and attaches it.
	f.stub.setAttached(u"ses_c"_s, 0);
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_c"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, f.stub.info(u"ses_c"_s)}}}});
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QCOMPARE(f.workspace->visibleSessionIds(), (QStringList{u"ses_c"_s}));
	QTRY_VERIFY(f.workspace->session(u"ses_c"_s) != nullptr && f.workspace->session(u"ses_c"_s)->isAttached());
	QVERIFY(!f.workspace->session(u"ses_c"_s)->isForeground());
}

void TestWorkspace::staleZoomAndSingleToSplitAttachesDoNotReviveForegroundOrLeaveBlankTile()
{
	Fixture f(refgui::proto::ProtocolVersion, true, {}, [](StubServer& stub) {
		stub.add(u"ses_c"_s, 3);
	});
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);

	// 1. Zoom B while its background attach is still in flight, then unzoom before zoom replies.
	f.stub.holdAttach(true);
	f.workspace->toggleSplit();
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);
	QTRY_COMPARE(f.stub.heldAttachCount(), 2);
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_COMPARE(f.stub.heldAttachCount(), 3);
	f.workspace->unzoom();
	QCOMPARE(f.workspace->zoomedId(), QString());

	// Release late zoom attach first, then release remaining background attaches.
	f.stub.releaseAttachAt(2);
	QTRY_COMPARE(f.stub.info(u"ses_b"_s).value(u"attached"_s).toInt(), 0);
	f.stub.holdAttach(false);
	f.stub.releaseAttachAt(0);
	f.stub.releaseAttachAt(0);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QTRY_VERIFY(f.workspace->session(u"ses_c"_s)->isAttached());
	QVERIFY(!f.workspace->session(u"ses_b"_s)->isForeground());
	QCOMPARE(f.workspace->zoomedId(), QString());
	QTRY_COMPARE(f.stub.info(u"ses_b"_s).value(u"attached"_s).toInt(), 0);

	// 2. Zoom an already-attached tile, unzoom while zoom attach is held, then release the late zoom reply.
	f.stub.holdAttach(true);
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_COMPARE(f.stub.heldAttachCount(), 1);
	const qsizetype detachesBeforeUnzoom = f.stub.requests(u"detach"_s).size();
	f.workspace->unzoom();
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), detachesBeforeUnzoom + 1);
	QTest::qWait(settleMs);
	f.stub.holdAttach(false);
	f.stub.releaseAttachAt(0);
	QTRY_COMPARE(f.stub.requests(u"detach"_s).size(), detachesBeforeUnzoom + 2);
	QTRY_COMPARE(f.stub.info(u"ses_b"_s).value(u"attached"_s).toInt(), 0);
	QVERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QVERIFY(!f.workspace->session(u"ses_b"_s)->isForeground());
	QCOMPARE(f.workspace->zoomedId(), QString());

	// 3. Single-view switch to B in flight, immediately enter split view: stale reply detaches and re-queues tile.
	f.workspace->toggleSplit();
	QTRY_VERIFY(!f.workspace->isSplitView());
	QTRY_VERIFY(!f.workspace->session(u"ses_b"_s)->isAttached());
	QTRY_VERIFY(!f.workspace->session(u"ses_c"_s)->isAttached());
	f.stub.holdAttach(true);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.stub.heldAttachCount(), 1);
	QVERIFY(f.workspace->session(u"ses_b"_s)->isAttaching());
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);
	QTRY_COMPARE(f.stub.heldAttachCount(), 2);
	f.stub.holdAttach(false);
	f.stub.releaseAttachAt(0);
	f.stub.releaseAttachAt(0);
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->isAttached());
	QTRY_VERIFY(f.workspace->session(u"ses_c"_s)->isAttached());
	QVERIFY(!f.workspace->session(u"ses_b"_s)->isForeground());
	QCOMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTRY_COMPARE(f.stub.info(u"ses_b"_s).value(u"attached"_s).toInt(), 0);
}

void TestWorkspace::chatSessionImageEpochsStayBoundedAndRefreshAfterEviction()
{
	const QJsonObject imgMsg{
		{u"id"_s, u"m_img"_s},
		{u"role"_s, u"user"_s},
		{u"time"_s, 1},
		{u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"image"_s},
		                                    {u"id"_s, u"m_img:0:0"_s},
		                                    {u"mime"_s, u"image/png"_s},
		                                    {u"data"_s, QString()},
		                                    {u"size"_s, 64},
		                                    {u"name"_s, u"shot.png"_s}}}},
	};
	Fixture f(refgui::proto::ProtocolVersion, false, QJsonArray{imgMsg});
	ChatSession* session = f.workspace->current();
	QVERIFY(session != nullptr);
	QTRY_VERIFY(session->isAttached());
	f.workspace->settings()->setMessageWindowSize(5);

	const quint64 firstEpoch = session->messageImageEpoch(u"m_img:0:0"_s);
	QVERIFY(firstEpoch > 0);
	QCOMPARE(session->messageImageEpoch(u"m_img:0:0"_s), firstEpoch);
	QCOMPARE(session->trackedMessageImageEpochCount(), qsizetype(1));

	// Evict m_img and many pure-text messages by sliding the window forward.
	for(int i = 0; i < 25; ++i)
	{
		const QJsonObject msg{
			{u"id"_s, u"m_txt_%1"_s.arg(i)},
			{u"role"_s, u"user"_s},
			{u"time"_s, 2 + i},
			{u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"line %1"_s.arg(i)}, {u"time"_s, 2 + i}}}},
		};
		f.fake.send({{u"kind"_s, u"event"_s},
		             {u"session_id"_s, u"ses_a"_s},
		             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s}, {u"message"_s, msg}}}});
	}
	QTRY_COMPARE(session->totalMessages(), 26);
	QTRY_COMPARE(session->trackedMessageImageEpochCount(), qsizetype(0));
	QCOMPARE(session->messageImageEpoch(u"m_img:0:0"_s), quint64(0));
	QCOMPARE(session->trackedMessageImageEpochCount(), qsizetype(0));

	// Re-entering the window allocates a strictly newer epoch to bust cached thumbnails.
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"reset"_s}, {u"messages"_s, QJsonArray{imgMsg}}}}});
	QTRY_COMPARE(session->totalMessages(), 1);
	const quint64 secondEpoch = session->messageImageEpoch(u"m_img:0:0"_s);
	QVERIFY(secondEpoch > firstEpoch);
	QCOMPARE(session->messageImageEpoch(u"m_img:0:0"_s), secondEpoch);
	QCOMPARE(session->trackedMessageImageEpochCount(), qsizetype(1));
}

QTEST_MAIN(TestWorkspace)
#include "tst_workspace.moc"
