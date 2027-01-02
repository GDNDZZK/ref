#include "app/app_translator.h"
#include "app/chat_image_provider.h"
#include "app/chat_session.h"
#include "app/clipboard.h"
#include "app/image_export.h"
#include "app/markdown_document.h"
#include <QBuffer>
#include "app/composer_model_type.h"
#include "composer/completion_item_model.h"
#include "app/smooth_wheel_item.h"
#include "app/link_colorizer.h"
#include "app/local_only_network.h"
#include "app/notification_center_type.h"
#include "app/question_prompt_type.h"
#include "app/qml_types.h"
#include "app/system_fonts.h"
#include "app/text_edit_support.h"
#include "app/tile_model.h"
#include "app/tile_stage.h"
#include "app/tool_info.h"
#include "app/workspace.h"
#include "fake_backend.h"
#include "icons/icon_provider.h"
#include "math/math_image_provider.h"
#include "mermaid/mermaid_image_provider.h"
#include "notify/notification_center.h"
#include "notify/notifier.h"
#include "session/preview_image.h"
#include "session_test_data.h"

#include <QClipboard>
#include <QCoreApplication>
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QImage>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJSValue>
#include "workspace/config_json_patcher.h"
#include <QJsonObject>
#include <QLocale>
#include <QNativeGestureEvent>
#include <QPointingDevice>
#include <QQmlComponent>
#include <QQmlContext>
#include <QPointer>
#include <QQmlEngine>
#include <QQmlError>
#include <QQuickItem>
#include <QQuickStyle>
#include <QQuickTextDocument>
#include <QQuickTextureFactory>
#include <QQuickWindow>
#include <QScopeGuard>
#include <QSemaphore>
#include <QSignalMapper>
#include <QSignalSpy>
#include <QStyleHints>
#include <QTemporaryDir>
#include <QTextBlock>
#include <QTextDocument>
#include <QTextCharFormat>
#include <QTextFragment>
#include <QTextImageFormat>
#include <QTextLayout>
#include <QUrl>
#include <QWheelEvent>
#include <QtTest>
#include <atomic>
#include <deque>
#include <memory>
#include <algorithm>
#include <functional>

using namespace Qt::StringLiterals;
using namespace refgui;
using namespace refgui::test;
using refgui::client::Backend;

namespace
{

// A 1x1 transparent PNG, the picture the stub serves for every get_image.
const QString Png1x1Base64 = u"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="_s;

class StubMainServer
{
public:
	explicit StubMainServer(FakeBackend& fake)
		: m_fake(fake)
	{
		fake.onRequest = [this](const QJsonObject& request) { answer(request); };
		fake.onHello = [this](const QJsonObject& hello) { m_fake.respondHello(hello, refgui::proto::ProtocolVersion, m_readonly); };
	}

	void setReadOnly(bool readonly) { m_readonly = readonly; }
	QString imageData = Png1x1Base64;
	QString imageFailure;
	bool deferImages = false;
	QList<QJsonObject> imageRequests;
	void answerImage(const QJsonObject& request, const QString& data)
	{
		m_fake.respond(request, {{u"image"_s, QJsonObject{{u"mime"_s, u"image/png"_s}, {u"data"_s, data}, {u"id"_s, request.value(u"image_id"_s)}}}});
	}
	void setGoalFileHandler(std::function<void(const QJsonObject&)> handler) { m_goalFileHandler = std::move(handler); }
	void add(const QString& id, qint64 created)
	{
		m_sessions.insert(id, sessionInfoJson(id, {.title = u"Session "_s + id, .createdAt = created}));
	}

	void setSession(const QString& id, const QJsonObject& info) { m_sessions.insert(id, info); }
	void removeSession(const QString& id) { m_sessions.remove(id); broadcastSessions(); }
	void addHistory(const QString& id, const QJsonObject& info) { m_history.insert(id, info); }
	void addArchivedHistory(const QString& id, const QJsonObject& info) { m_archivedSessions.insert(id, info); }
	void broadcastSessions() { m_fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, list()}}); }
	QSet<QString> failForegroundAttachIds;
	void setMessages(const QString& id, const QJsonArray& messages) { m_messages.insert(id, messages); }
	void setTodos(const QString& id, const QJsonArray& todos) { m_sessions[id][u"todos"_s] = todos; }
	QString savedConfigRawText() const { return m_configRawText; }
	void setConfigRawText(const QString& text) { m_configRawText = text; }
	void setConfigSubscription(std::optional<QJsonObject> sub) { m_configSubscription = std::move(sub); }
	int saveConfigCalls() const { return m_saveConfigCalls; }
	QString configRevision() const { return u"v%1"_s.arg(configGeneration); }
	int configGeneration = 1;
	bool rejectConfigRead = false;
	bool rejectConfigSave = false;
	bool staleConfigSave = false;
	std::optional<QJsonArray> previewRelease;
	QJsonArray configChanges;
	QString previewText;
	QJsonArray previewChanges;
	QJsonObject lastPreview;
	QJsonObject lastSave;
	std::optional<QJsonArray> savedChanges;
	int setAgentCalls() const { return m_setAgentCalls; }
	QStringList shellCommands() const { return m_shellCommands; }
	QList<QJsonObject> listDirsRequests() const { return m_listDirsRequests; }
	void setModels(const QJsonArray& models) { m_models = models; }
	void setAgents(const QJsonArray& agents) { m_agents = agents; }
	QList<QJsonObject> setVariantRequests() const { return m_setVariantRequests; }
	void setFiles(const QStringList& files) { m_files = files; }
	void setPagedMessages(const QString& id, const QJsonArray& allMessages, int startSeq, const QJsonArray& layoutMetas)
	{
		m_fullMessages.insert(id, allMessages);
		m_pagedStartSeq.insert(id, startSeq);
		m_layoutMetas.insert(id, layoutMetas);
		QJsonArray tail;
		for(int i = startSeq; i < allMessages.size(); ++i)
		{
			tail.append(allMessages.at(i));
		}
		m_messages.insert(id, tail);
	}
	QList<std::pair<quint64, quint64>> rangeRequests() const { return m_rangeRequests; }
	void clearRangeRequests() { m_rangeRequests.clear(); }
	void setUpdateStatus(const QJsonObject& status) { m_updateStatus = status; }
	void setCheckUpdateCatalog(const std::optional<QJsonObject>& catalog) { m_checkUpdateCatalog = catalog; }
	void setCheckUpdateStatus(const QJsonObject& status) { m_checkUpdateStatus = status; }
	void setReleasesPage(int page, const QJsonObject& payload) { m_releasesPages.insert(page, payload); }
	void setReleasesPageForFilter(bool includePrerelease, int page, const QJsonObject& payload) { m_filteredReleasesPages.insert({includePrerelease, page}, payload); }
	void setReleasesCatalog(const QJsonArray& releases) { m_releasesCatalog = releases; m_hasReleasesCatalog = true; }
	void setReleasesCatalogForFilter(bool includePrerelease, const QJsonArray& releases) { m_filteredReleasesCatalog.insert(includePrerelease, releases); }
	void setReleaseNotes(const QString& tag, const QJsonObject& summary) { m_releaseNotes.insert(tag, summary); }
	void setReleaseNotesError(const QString& tag, const QString& error) { m_releaseNotesErrors.insert(tag, error); }
	void setDefaultReleasesIncludePrerelease(bool enabled) { m_defaultReleasesIncludePrerelease = enabled; }
	void pushUpdateStatus(const QJsonObject& status) { m_fake.send({{u"kind"_s, u"update_status"_s}, {u"status"_s, status}}); }
	void pushUpdateApplying(const QString& fromVersion, const QString& toVersion, bool relaunch)
	{
		m_fake.send({{u"kind"_s, u"update_applying"_s},
		             {u"from_version"_s, fromVersion},
		             {u"to_version"_s, toVersion},
		             {u"relaunch"_s, relaunch}});
	}
	QList<QJsonObject> updateRequests() const { return m_updateRequests; }
	void clearUpdateRequests() { m_updateRequests.clear(); }
	void pushQuestion(const QString& sessionId, const QJsonObject& request)
	{
		m_fake.send({{u"kind"_s, u"event"_s},
		             {u"session_id"_s, sessionId},
		             {u"event"_s, QJsonObject{{u"type"_s, u"question"_s}, {u"request"_s, request}}}});
	}
	void pushQuestionResolved(const QString& sessionId, const QString& callId)
	{
		m_fake.send({{u"kind"_s, u"event"_s},
		             {u"session_id"_s, sessionId},
		             {u"event"_s, QJsonObject{{u"type"_s, u"question_resolved"_s}, {u"call_id"_s, callId}}}});
	}
	QList<QJsonObject> questionReplies() const { return m_questionReplies; }
	void clearQuestionReplies() { m_questionReplies.clear(); }
private:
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
		if(op == u"attach"_s)
		{
			if(request.value(u"foreground"_s).toBool() && failForegroundAttachIds.contains(id))
			{
				m_fake.fail(request, u"Attach failed"_s);
				return;
			}
			QJsonObject info = m_sessions.value(id);
			if(info.isEmpty() && m_archivedSessions.contains(id))
			{
				info = m_archivedSessions.value(id);
			}
			else if(info.isEmpty() && m_history.contains(id))
			{
				info = m_history.take(id);
				info[u"live"_s] = true;
			}
			info[u"attached"_s] = request.value(u"foreground"_s).toBool() ? 1 : 0;
			m_sessions[id] = info;
			QJsonObject snap{{u"info"_s, info},
			                 {u"messages"_s, m_messages.value(id)},
			                 {u"pending_questions"_s, QJsonArray()},
			                 {u"more_before"_s, false}};
			if(m_fullMessages.contains(id))
			{
				const QJsonArray& all = m_fullMessages[id];
				snap.insert(u"total_messages"_s, all.size());
				snap.insert(u"start_seq"_s, m_pagedStartSeq.value(id));
				snap.insert(u"layout_metas"_s, m_layoutMetas.value(id));
				snap.insert(u"more_before"_s, m_pagedStartSeq.value(id) > 0);
			}
			m_fake.respond(request, {{u"snapshot"_s, snap}});
			m_fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, list()}});
		}
		else if(op == u"detach"_s || op == u"background"_s)
		{
			bool wasAttached = false;
			if(m_sessions.contains(id))
			{
				const int prev = m_sessions[id].value(u"attached"_s).toInt();
				if(prev > 0)
				{
					m_sessions[id][u"attached"_s] = prev - 1;
					wasAttached = true;
				}
			}
			if(wasAttached)
			{
				m_fake.send({{u"kind"_s, u"event"_s},
				             {u"session_id"_s, id},
				             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, m_sessions.value(id)}}}});
			}
			m_fake.respond(request, {});
		}
		else if(op == u"close"_s)
		{
			if(m_sessions.contains(id))
			{
				QJsonObject closed = m_sessions.take(id);
				closed[u"live"_s] = false;
				closed[u"attached"_s] = 0;
				m_history.insert(id, closed);
			}
			m_fake.respond(request, {});
			broadcastSessions();
		}
		else if(op == u"list_sessions"_s || op == u"watch_all"_s)
		{
			m_fake.respond(request, {{u"sessions"_s, list()}});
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
			broadcastSessions();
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
			const QList<QJsonObject> source = excludeLive ? m_history.values() : (m_sessions.values() + m_history.values());
			for(const QJsonObject& info : source)
			{
				if(excludeLive && info.value(u"live"_s).toBool(false))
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
		else if(op == u"get_config"_s || op == u"reload_config"_s)
		{
			m_fake.respond(request,
			               {{u"config"_s,
			                 QJsonObject{{u"default_agent"_s, u"build"_s},
			                             {u"agents"_s, m_agents},
			                             {u"models"_s, m_models},
			                             {u"commands"_s, QJsonArray{QJsonObject{{u"name"_s, u"review"_s}, {u"description"_s, u"Review diff"_s}, {u"source"_s, u"config"_s}}}}}},
			                {u"warnings"_s, QJsonArray()}});
		}
		else if(op == u"set_agent"_s)
		{
			++m_setAgentCalls;
			m_sessions[id][u"agent"_s] = request.value(u"agent"_s);
			const QJsonObject updated = m_sessions.value(id);
			m_fake.respond(request, {{u"session"_s, updated}});
			m_fake.send({{u"kind"_s, u"event"_s},
			             {u"session_id"_s, id},
			             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, updated}}}});
		}
		else if(op == u"set_model"_s)
		{
			m_sessions[id][u"model"_s] = request.value(u"model"_s);
			const QJsonObject updated = m_sessions.value(id);
			m_fake.respond(request, {{u"session"_s, updated}});
			m_fake.send({{u"kind"_s, u"event"_s},
			             {u"session_id"_s, id},
			             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, updated}}}});
		}
		else if(op == u"set_title"_s)
		{
			m_sessions[id][u"title"_s] = request.value(u"title"_s).toString();
			m_fake.respond(request, {{u"session"_s, m_sessions.value(id)}});
			broadcastSessions();
		}
		else if(op == u"set_variant"_s)
		{
			m_setVariantRequests.append(request);
			QJsonObject modelObj = m_sessions[id].value(u"model"_s).toObject();
			if(request.contains(u"variant"_s) && !request.value(u"variant"_s).toString().isEmpty())
			{
				modelObj.insert(u"variant"_s, request.value(u"variant"_s).toString());
			}
			else
			{
				modelObj.insert(u"variant"_s, u"high"_s);
			}
			m_sessions[id].insert(u"model"_s, modelObj);
			const QJsonObject updated = m_sessions.value(id);
			m_fake.respond(request, {{u"session"_s, updated}});
			m_fake.send({{u"kind"_s, u"event"_s},
			             {u"session_id"_s, id},
			             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, updated}}}});
		}
		else if(op == u"prompt"_s)
		{
			m_fake.respond(request, {{u"queued"_s, false}, {u"message_id"_s, u"u_prompt_1"_s}});
		}
		else if(op == u"shell"_s)
		{
			m_shellCommands.append(request.value(u"command"_s).toString());
			m_fake.respond(request, {});
		}
		else if(op == u"list_dirs"_s)
		{
			m_listDirsRequests.append(request);
			const bool wantFiles = request.value(u"include_files"_s).toBool();
			m_fake.respond(request, {{u"path"_s, u"/work"_s}, {u"dirs"_s, QJsonArray{u"docs"_s, u"src"_s}}, {u"files"_s, wantFiles ? QJsonArray{u"README.md"_s} : QJsonArray()}});
		}
		else if(op == u"list_files"_s)
		{
			m_fake.respond(request, {{u"files"_s, QJsonArray::fromStringList(m_files)}});
		}
		else if(op == u"list_binaries"_s)
		{
			m_fake.respond(request, {{u"binaries"_s, QJsonArray{u"cargo"_s, u"cat"_s, u"catfish"_s}}});
		}
		else if(op == u"complete_shell"_s)
		{
			m_fake.respond(request, {{u"items"_s, QJsonArray()}});
		}
		else if(op == u"mcp_status"_s)
		{
			m_fake.respond(request, {{u"servers"_s, QJsonArray()}});
		}
		else if(op == u"preview_config_reset"_s)
		{
			QVERIFY(m_configSubscription);
			lastPreview = request;
			QCOMPARE(request.value(u"file"_s).toString(), u"ref.json"_s);
			QCOMPARE(request.value(u"expected_revision"_s).toString(), configRevision());
			const auto target = request.value(u"target"_s).toObject();
			auto released = request.value(u"release_ids"_s).toArray();
			if(target.value(u"kind"_s).toString() == u"items"_s && configChanges.isEmpty())
			{
				const auto draftPaths = target.value(u"draft_paths"_s).toArray();
				QCOMPARE(draftPaths.size(), 1);
				QCOMPARE(draftPaths.first().toArray(), QJsonArray{u"model"_s});
			}
			for(const auto& change : std::as_const(configChanges))
			{
				const auto changeId = change.toObject().value(u"id"_s);
				if(!released.contains(changeId) && (target.value(u"kind"_s).toString() == "all"_L1 || target.value(u"ids"_s).toArray().contains(changeId)))
				{
					released.append(changeId);
				}
			}
			if(previewRelease)
			{
				released = *previewRelease;
				previewRelease.reset();
			}
			m_fake.respond(request, {{u"file"_s, u"ref.json"_s}, {u"revision"_s, configRevision()},
			                         {u"raw_text"_s, previewText.isEmpty() ? m_configRawText : previewText},
			                         {u"release_ids"_s, released}, {u"changes"_s, previewChanges}});
		}
		else if(op == u"get_config_files"_s || op == u"save_config_file"_s || op == u"create_config_file"_s || op == u"select_config_file"_s || op == u"delete_config_file"_s || op == u"set_config_subscription"_s || op == u"refresh_config_subscription"_s)
		{
			if(op == u"get_config_files"_s && rejectConfigRead)
			{
				m_fake.fail(request, u"unavailable"_s, u"not_found"_s);
				return;
			}
			if(op == u"save_config_file"_s)
			{
				lastSave = request;
				++m_saveConfigCalls;
				if(rejectConfigSave)
				{
					m_fake.fail(request, u"rejected"_s);
					return;
				}
				if(m_configSubscription)
				{
					QCOMPARE(request.value(u"expected_revision"_s).toString(), configRevision());
				}
				const bool stale = staleConfigSave;
				staleConfigSave = false;
				if(!stale)
				{
					m_configRawText = request.value(u"content"_s).toString();
				}
				if(!stale && m_configSubscription)
				{
					++configGeneration;
					QJsonArray retained;
					for(const auto& mark : std::as_const(configChanges))
					{
						if(!request.value(u"release_ids"_s).toArray().contains(mark.toObject().value(u"id"_s)))
						{
							retained.append(mark);
						}
					}
					configChanges = savedChanges.value_or(retained);
					savedChanges.reset();
				}
			}
			else if(op == u"set_config_subscription"_s)
			{
				const QJsonValue subVal = request.value(u"subscription"_s);
				m_configSubscription = subVal.isObject() ? std::optional<QJsonObject>(subVal.toObject()) : std::nullopt;
			}
			const auto parsed = refgui::workspace::ConfigJsonPatcher::parseJsonc(m_configRawText);
			const QJsonObject rootObj = parsed ? parsed->root() : QJsonObject{};
			QJsonObject fileEntry{
				{u"file"_s, u"ref.json"_s},
				{u"active"_s, true},
				{u"exists"_s, true},
				{u"label"_s, rootObj.value(u"$name"_s)},
				{u"summary"_s, u"anthropic/claude-sonnet-4-5"_s},
				{u"modified_at"_s, 1700000000},
				{u"size"_s, m_configRawText.toUtf8().size()},
				{u"is_external"_s, false},
			};
			if(m_configSubscription)
			{
				fileEntry.insert(u"subscription"_s, *m_configSubscription);
			}
			QJsonObject infoObj{
				{u"config_dir"_s, u"/tmp/ref-cfg"_s},
				{u"files"_s, QJsonArray{fileEntry}},
				{u"selected_file"_s, u"ref.json"_s},
				{u"raw_text"_s, m_configRawText},
				{u"parsed"_s, parsed ? QJsonValue(rootObj) : QJsonValue::Null},
				{u"has_jsonc_override"_s, false},
				{u"project_overrides"_s, QJsonArray{}},
				{u"warnings"_s, QJsonArray{}},
				{u"env_status"_s, QJsonObject{{u"ANTHROPIC_API_KEY"_s, true}}},
			};
			if(m_configSubscription)
			{
				infoObj.insert(u"subscription_edits"_s, QJsonObject{{u"revision"_s, configRevision()}, {u"status"_s, u"ready"_s}, {u"changes"_s, configChanges}});
			}
			if(!parsed)
			{
				infoObj.insert(u"parse_error"_s, parsed.error().message);
			}
			m_fake.respond(request, infoObj);
		}
		else if(op == u"get_image"_s)
		{
			imageRequests.append(request);
			if(!imageFailure.isEmpty())
			{
				m_fake.fail(request, u"failed"_s, imageFailure);
			}
			else if(!deferImages)
			{
				answerImage(request, imageData);
			}
		}
		else if(op == u"answer_restore"_s)
		{
			// Like the server: the frame that ends the offer goes out before the response.
			m_fake.send({{u"kind"_s, u"restore_offer"_s}, {u"offer"_s, QJsonValue::Null}, {u"restored_ids"_s, QJsonArray{}}});
			m_fake.respond(request, {{u"restored_ids"_s, QJsonArray{}}, {u"failed"_s, QJsonArray{}}});
		}
		else if(op == u"get_goal_file"_s)
		{
			if(m_goalFileHandler)
			{
				m_goalFileHandler(request);
			}
			else
			{
				m_fake.fail(request, u"unexpected get_goal_file"_s);
			}
		}
		else if(op == u"create_session"_s)
		{
			const QString createdId = u"ses_created_%1"_s.arg(++m_created);
			QJsonObject info = sessionInfoJson(createdId, {.title = u"Session "_s + createdId, .cwd = request.value(u"cwd"_s).toString(u"/work"_s), .createdAt = 100 + m_created});
			m_sessions.insert(createdId, info);
			m_fake.respond(request, {{u"session"_s, info}});
			m_fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, list()}});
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
			broadcastSessions();
		}
		else if(op == u"create_group"_s)
		{
			const QString gid = u"grp_%1"_s.arg(++m_groupSeq);
			const QString name = request.value(u"name"_s).toString().isEmpty() ? u"Group %1"_s.arg(m_groupSeq) : request.value(u"name"_s).toString();
			const bool stashLive = request.value(u"stash_live"_s).toBool(true);
			QJsonArray members;
			int pos = 0;
			for(const QJsonValue& val : request.value(u"session_ids"_s).toArray())
			{
				const QString sid = val.toString();
				if(m_sessions.contains(sid))
				{
					if(stashLive)
					{
						m_sessions[sid][u"live"_s] = false;
						m_sessions[sid][u"attached"_s] = 0;
					}
					members.append(QJsonObject{{u"session_id"_s, sid}, {u"position"_s, pos++}, {u"info"_s, m_sessions.value(sid)}});
				}
			}
			const QJsonObject group{{u"id"_s, gid}, {u"name"_s, name}, {u"locked"_s, false}, {u"created_at"_s, 1000}, {u"updated_at"_s, 1000}, {u"members"_s, members}};
			m_groups.prepend(group);
			m_fake.respond(request, {{u"group"_s, group}, {u"groups"_s, m_groups}});
			if(stashLive)
			{
				broadcastSessions();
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
			broadcastSessions();
		}
		else if(op == u"restore_group_member"_s)
		{
			const QString gid = request.value(u"group_id"_s).toString();
			const QString sid = request.value(u"session_id"_s).toString();
			bool restored = false;
			for(int i = 0; i < m_groups.size(); ++i)
			{
				QJsonObject g = m_groups.at(i).toObject();
				if(g.value(u"id"_s).toString() == gid)
				{
					QJsonArray members = g.value(u"members"_s).toArray();
					for(int j = 0; j < members.size(); ++j)
					{
						QJsonObject m = members.at(j).toObject();
						if(m.value(u"session_id"_s).toString() == sid)
						{
							if(m_sessions.contains(sid) && !m_sessions[sid].value(u"live"_s).toBool(true))
							{
								m_sessions[sid][u"live"_s] = true;
								restored = true;
							}
							m[u"info"_s] = m_sessions.value(sid);
							members[j] = m;
						}
					}
					g[u"members"_s] = members;
					m_groups[i] = g;
				}
			}
			m_fake.respond(request, {{u"restored"_s, restored}, {u"groups"_s, m_groups}});
			if(restored)
			{
				broadcastSessions();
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
					for(const QJsonValue& val : g.value(u"members"_s).toArray())
					{
						QJsonObject m = val.toObject();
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
		else if(op == u"messages"_s && request.contains(u"start_seq"_s))
		{
			const quint64 startSeq = static_cast<quint64>(request.value(u"start_seq"_s).toInteger());
			const quint64 endSeq = static_cast<quint64>(request.value(u"end_seq"_s).toInteger());
			const int limit = request.value(u"limit"_s).toInt(100);
			m_rangeRequests.append({startSeq, endSeq});
			const QJsonArray& all = m_fullMessages[id];
			const quint64 clampedStart = std::min<quint64>(startSeq, static_cast<quint64>(all.size()));
			const quint64 clampedEnd = std::min<quint64>({endSeq, static_cast<quint64>(all.size()), clampedStart + static_cast<quint64>(std::max(1, limit))});
			QJsonArray page;
			for(quint64 k = clampedStart; k < clampedEnd; ++k)
			{
				page.append(all.at(static_cast<qsizetype>(k)));
			}
			m_fake.respond(request, {{u"messages"_s, page},
			                         {u"more_before"_s, clampedStart > 0},
			                         {u"start_seq"_s, static_cast<qint64>(clampedStart)},
			                         {u"end_seq"_s, static_cast<qint64>(clampedEnd)}});
		}
		else if(op == u"messages"_s && request.contains(u"before"_s))
		{
			const QString beforeId = request.value(u"before"_s).toString();
			const int limit = std::max(1, request.value(u"limit"_s).toInt(100));
			const QJsonArray& all = m_fullMessages[id];
			int beforeIdx = static_cast<int>(all.size());
			for(int i = 0; i < all.size(); ++i)
			{
				if(all.at(i).toObject().value(u"id"_s).toString() == beforeId)
				{
					beforeIdx = i;
					break;
				}
			}
			const int startIdx = std::max(0, beforeIdx - limit);
			QJsonArray page;
			for(int k = startIdx; k < beforeIdx; ++k)
			{
				page.append(all.at(k));
			}
			m_fake.respond(request, {{u"messages"_s, page},
			                         {u"more_before"_s, startIdx > 0},
			                         {u"start_seq"_s, startIdx},
			                         {u"end_seq"_s, beforeIdx}});
		}
		else if(op == u"run_tool_now"_s)
		{
			m_fake.respond(request, {{u"ran"_s, true}});
		}
		else if(op == u"resolve_sessions"_s)
		{
			QJsonObject resolved;
			const QList<QJsonObject> all = m_sessions.values() + m_history.values() + m_archivedSessions.values();
			for(const QJsonValue& val : request.value(u"queries"_s).toArray())
			{
				const QString query = val.toString().trimmed();
				if(query.isEmpty())
				{
					continue;
				}
				if(m_sessions.contains(query) || m_history.contains(query) || m_archivedSessions.contains(query))
				{
					resolved.insert(query, query);
					continue;
				}
				QStringList liveMatches;
				QStringList persistedMatches;
				for(const QJsonObject& info : all)
				{
					if(info.value(u"name"_s).toString().trimmed() == query)
					{
						const QString sid = info.value(u"id"_s).toString();
						if(info.value(u"live"_s).toBool(false))
						{
							liveMatches.append(sid);
						}
						else
						{
							persistedMatches.append(sid);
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
			m_updateRequests.append(request);
			m_fake.respond(request, {{u"status"_s, currentUpdateStatus()}});
		}
		else if(op == u"check_update"_s)
		{
			m_updateRequests.append(request);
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
		else if(op == u"list_releases"_s)
		{
			m_updateRequests.append(request);
			const bool includePrerelease = request.contains(u"include_prerelease"_s)
				? request.value(u"include_prerelease"_s).toBool(false)
				: defaultIncludePrerelease();
			if(request.value(u"summary_only"_s).toBool(false)
			   && (m_filteredReleasesCatalog.contains(includePrerelease) || m_hasReleasesCatalog))
			{
				const QJsonArray source = m_filteredReleasesCatalog.contains(includePrerelease)
					? m_filteredReleasesCatalog.value(includePrerelease)
					: m_releasesCatalog;
				QJsonArray stripped;
				for(const QJsonValue& val : source)
				{
					QJsonObject item = val.toObject();
					item.remove(u"body"_s);
					stripped.append(item);
				}
				m_fake.respond(request, QJsonObject{{u"releases"_s, stripped}, {u"page"_s, 1}, {u"has_more"_s, false}, {u"include_prerelease"_s, includePrerelease}});
				return;
			}
			const int page = request.value(u"page"_s).toInt(1);
			const auto filteredKey = std::make_pair(includePrerelease, page);
			QJsonObject payload = m_filteredReleasesPages.contains(filteredKey)
				? m_filteredReleasesPages.value(filteredKey)
				: m_releasesPages.value(page);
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
			m_updateRequests.append(request);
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
		else if(op == u"apply_update"_s)
		{
			m_updateRequests.append(request);
			QJsonObject st = currentUpdateStatus();
			st[u"phase"_s] = u"downloading"_s;
			m_updateStatus = st;
			m_fake.respond(request, {{u"status"_s, st}});
		}
		else if(op == u"ack_updated"_s)
		{
			m_updateRequests.append(request);
			QJsonObject st = currentUpdateStatus();
			st.remove(u"just_updated_from"_s);
			m_updateStatus = st;
			m_fake.respond(request, {{u"status"_s, st}});
		}
		else if(op == u"question_reply"_s)
		{
			m_questionReplies.append(request);
			m_fake.respond(request, {});
		}
		else
		{
			m_fake.respond(request, {});
		}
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

	FakeBackend& m_fake;
	QMap<QString, QJsonObject> m_sessions;
	QMap<QString, QJsonObject> m_history;
	QMap<QString, QJsonObject> m_archivedSessions;
	QMap<QString, QJsonArray> m_messages;
	QMap<QString, QJsonArray> m_fullMessages;
	QMap<QString, int> m_pagedStartSeq;
	QMap<QString, QJsonArray> m_layoutMetas;
	QList<std::pair<quint64, quint64>> m_rangeRequests;
	int m_created = 0;
	QString m_configRawText = u"// Keep user header comment\n{\n  \"model\": \"anthropic/claude-sonnet-4-5\",\n  \"extraFutureSetting\": {\"preserve\": true}\n}\n"_s;
	std::optional<QJsonObject> m_configSubscription;
	int m_saveConfigCalls = 0;
	int m_setAgentCalls = 0;
	QStringList m_shellCommands;
	QList<QJsonObject> m_listDirsRequests;
	QJsonArray m_models;
	QJsonArray m_agents{QJsonObject{{u"name"_s, u"build"_s}, {u"description"_s, u"Build"_s}},
	                    QJsonObject{{u"name"_s, u"plan"_s}, {u"description"_s, u"Plan"_s}}};
	QList<QJsonObject> m_setVariantRequests;
	QStringList m_files;
	QJsonArray m_groups;
	int m_groupSeq = 0;
	QJsonObject m_updateStatus;
	std::optional<QJsonObject> m_checkUpdateCatalog;
	QJsonObject m_checkUpdateStatus;
	QMap<int, QJsonObject> m_releasesPages;
	QMap<std::pair<bool, int>, QJsonObject> m_filteredReleasesPages;
	QList<QJsonObject> m_updateRequests;
	QList<QJsonObject> m_questionReplies;
	QJsonArray m_releasesCatalog;
	bool m_hasReleasesCatalog = false;
	QMap<bool, QJsonArray> m_filteredReleasesCatalog;
	QMap<QString, QJsonObject> m_releaseNotes;
	QMap<QString, QString> m_releaseNotesErrors;
	int m_pinSeq = 0;
	bool m_defaultReleasesIncludePrerelease = false;
	bool m_readonly = false;
	std::function<void(const QJsonObject&)> m_goalFileHandler;
};

QJsonArray manyMessagesJson()
{
	QJsonArray messages;
	for(int i = 0; i < 24; ++i)
	{
		messages.append(QJsonObject{{u"id"_s, u"u%1"_s.arg(i)},
		                            {u"role"_s, u"user"_s},
		                            {u"time"_s, 10 + i * 2},
		                            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Prompt %1"_s.arg(i)}, {u"time"_s, 10 + i * 2}}}}});
		messages.append(QJsonObject{{u"id"_s, u"a%1"_s.arg(i)},
		                            {u"role"_s, u"assistant"_s},
		                            {u"time"_s, 11 + i * 2},
		                            {u"time_end"_s, 12 + i * 2},
		                            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Reply %1\nLine 2\nLine 3"_s.arg(i)}, {u"time"_s, 11 + i * 2}}}}});
	}
	return messages;
}

template<typename Predicate>
QQuickItem* findItem(QQuickItem* root, Predicate&& predicate)
{
	if(root == nullptr)
	{
		return nullptr;
	}
	if(predicate(root))
	{
		return root;
	}
	for(QQuickItem* child : root->childItems())
	{
		if(QQuickItem* found = findItem(child, predicate))
		{
			return found;
		}
	}
	return nullptr;
}

QQuickItem* findByTypePrefix(QQuickItem* root, const char* prefix)
{
	return findItem(root, [prefix](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith(prefix);
	});
}

void collectTiles(QQuickItem* item, QList<QQuickItem*>& tiles)
{
	if(QByteArray(item->metaObject()->className()).startsWith("Tile_QMLTYPE"))
	{
		tiles.append(item);
	}
	for(QQuickItem* child : item->childItems())
	{
		collectTiles(child, tiles);
	}
}

// Whether every tile sits on the rect the grid computes for its place, as TileGrid's delegate
// does; a tile that stopped following its slot (a frozen binding) misses after the grid moved.
bool tilesOnTheGrid(QQuickItem* windowContent, QQuickItem* grid)
{
	constexpr qreal Tolerance = 0.5;
	QList<QQuickItem*> tiles;
	collectTiles(windowContent, tiles);
	bool any = false;
	for(QQuickItem* tile : tiles)
	{
		if(tile->property("leaving").toBool())
		{
			continue;
		}
		const int columns = grid->property("columns").toInt();
		const int rows = grid->property("rows").toInt();
		const int count = grid->property("count").toInt();
		const qreal padding = grid->property("padding").toReal();
		const qreal gap = grid->property("gap").toReal();
		const qreal tileHeight = grid->property("tileHeight").toReal();
		const int place = tile->property("place").toInt();
		const int row = place / columns;
		const int inRow = std::max(1, row == rows - 1 ? count - row * columns : columns);
		// Every other row runs right to left.
		const int column = row % 2 == 0 ? place - row * columns : inRow - 1 - (place - row * columns);
		const qreal slotWidth = (grid->width() - 2 * padding - (inRow - 1) * gap) / inRow;
		const qreal slotX = padding + column * (slotWidth + gap);
		const qreal slotY = grid->property("contentTop").toReal() + row * (tileHeight + gap);
		if(std::abs(tile->x() - slotX) > Tolerance || std::abs(tile->y() - slotY) > Tolerance
		   || std::abs(tile->width() - slotWidth) > Tolerance || std::abs(tile->height() - tileHeight) > Tolerance)
		{
			return false;
		}
		any = true;
	}
	return any;
}

void typeAsciiText(QQuickWindow* window, const QString& text)
{
	for(const QChar ch : text)
	{
		const Qt::Key key = ch.isLetter() ? static_cast<Qt::Key>(ch.toUpper().unicode()) : static_cast<Qt::Key>(ch.unicode());
		QTest::keyClick(window, key);
	}
}

struct MainFixture
{
	// Watch: what `ref-gui -w` starts with, split view and no current session.
	enum class Start { Attach, Watch };

	explicit MainFixture(Start start = Start::Attach)
	{
		stub.add(u"ses_a"_s, 1);
		stub.add(u"ses_b"_s, 2);
		stub.setMessages(u"ses_a"_s, manyMessagesJson());
		stub.setMessages(u"ses_b"_s, manyMessagesJson());

		refgui::cli::LaunchOptions options;
		options.directory = u"/work"_s;
		options.source = Backend::Mode::Remote{{fake.url(), u"token"_s}};
		if(start == Start::Watch)
		{
			options.watch = true;
		}
		else
		{
			options.start = {.kind = refgui::cli::SessionStart::Kind::Attach, .sessionId = u"ses_a"_s};
		}
		workspace = std::make_unique<Workspace>(options, dir.filePath(u"gui.json"_s));
		Workspace::setInstance(workspace.get());

		notifications = std::make_unique<refgui::notify::NotificationCenter>(workspace->connection().backend(),
		                                                                     refgui::notify::createPlatformNotifier());
		NotificationCenterForeign::instance = notifications.get();
		if(start == Start::Watch)
		{
			QTRY_VERIFY(workspace->isSplitView());
		}
		else
		{
			QTRY_VERIFY(workspace->current() != nullptr);
		}
	}

	~MainFixture()
	{
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		NotificationCenterForeign::instance = nullptr;
		Workspace::setInstance(nullptr);
	}
	QTemporaryDir dir;
	FakeBackend fake;
	StubMainServer stub{fake};
	std::unique_ptr<Workspace> workspace;
	std::unique_ptr<refgui::notify::NotificationCenter> notifications;
};

QJsonObject configPin(const QString& name)
{
	return {{u"id"_s, u"pin-"_s + name}, {u"path"_s, QJsonArray{name}}, {u"kind"_s, u"set"_s}, {u"blocked"_s, false}};
}

struct ConfigWindow : MainFixture
{
	QQmlEngine engine;
	QSignalSpy warnings{&engine, &QQmlEngine::warnings};
	std::unique_ptr<QObject> created;
	QQuickWindow* window = nullptr;
	QQuickItem* dialog = nullptr;

	void open(const QString& raw, bool subscribed = true)
	{
		stub.setConfigRawText(raw);
		if(subscribed)
		{
			stub.setConfigSubscription(QJsonObject{{u"url"_s, u"https://example.org/config"_s}});
		}
		engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
		engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(workspace.get())](const QString& id) {
			return ws ? ws->session(id) : nullptr;
		}));
		QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
		QVERIFY2(component.isReady(), qPrintable(component.errorString()));
		created.reset(component.create());
		window = qobject_cast<QQuickWindow*>(created.get());
		QVERIFY(window && QTest::qWaitForWindowExposed(window));
		workspace->commands()->run(u"config"_s);
		QTRY_VERIFY((dialog = findItem(window->contentItem(), [](auto* item) { return item->objectName() == "configDialog"_L1; })));
		QTRY_VERIFY(!workspace->configEditor()->isLoading());
	}

	QQuickItem* item(const QString& name) const
	{
		return findItem(dialog, [&](auto* node) { return node->objectName() == name; });
	}

	bool dirtySaveExposed(QQuickItem* save) const
	{
		if(!save || !save->isVisible() || !save->isEnabled() || save->width() <= 0 || save->height() <= 0)
			return false;

		// The bar becomes visible before its Column moves the footer out of the way.
		auto* bar = item(u"configDirtyConfirmBar"_s);
		auto* panel = item(u"configDialogPanel"_s);
		if(!bar || !panel || !qFuzzyCompare(panel->opacity(), 1.0))
			return false;

		auto* column = bar->parentItem();
		const auto center = save->mapToItem(column, save->boundingRect().center());
		return column->childAt(center.x(), center.y()) == bar;
	}
};

void wireImageEvictions(Workspace& workspace, ChatImageProvider& provider)
{
	auto* host = provider.cacheHost();
	QObject::connect(&workspace, &Workspace::sessionMessagesEvicted, host,
	                 [&provider](const QString& sid, const QStringList& ids) { provider.evictMessages(sid, ids); });
	QObject::connect(&workspace, &Workspace::sessionPreviewPartsEvicted, host,
	                 [&provider](const QString& sid, const QStringList& parts) { provider.evictPreviews(sid, parts); });
	QObject::connect(&workspace, &Workspace::clearPreviewsRequested, host,
	                 [&provider](const QString& sid) { provider.evictPreviews(sid); });
	QObject::connect(&workspace, &Workspace::sessionDropped, host, [&provider](ChatSession* session) {
		if(session)
		{
			provider.evictSession(session->sessionId());
		}
	});
	QObject::connect(&workspace, &Workspace::clearImageCacheRequested, host, [&provider] { provider.clearAll(); });
}

struct ImageTicket
{
	ImageTicket(ChatImageProvider& provider, const QString& sid, const QString& imageId)
		: response(provider.requestImageResponse(sid + u'/' + imageId, {}))
		, done(response.get(), &QQuickImageResponse::finished)
	{
	}

	std::unique_ptr<QQuickImageResponse> response;
	QSignalSpy done;
};

QString solidPng(const QSize& size, Qt::GlobalColor color)
{
	QImage raster(size, QImage::Format_RGB32);
	raster.fill(color);
	QBuffer buffer;
	if(!buffer.open(QIODevice::WriteOnly) || !raster.save(&buffer, "PNG"))
	{
		return {};
	}
	return QString::fromLatin1(buffer.data().toBase64());
}

void sendImageFailure(FakeBackend& fake, const QJsonObject& request, QJsonValue ok, const QString& code,
                      QJsonValue result = QJsonValue::Null)
{
	QJsonObject reply{{u"kind"_s, u"response"_s}, {u"id"_s, request.value(u"id"_s)}, {u"result"_s, result},
	                  {u"code"_s, code}, {u"error"_s, u"private image error"_s}};
	reply.insert(u"ok"_s, ok); // Undefined removes the field.
	fake.send(reply);
}

// Responses resume their waiters before the next frame on the same socket.
bool imageRepliesDelivered(MainFixture& f)
{
	const QString marker = u"image reply barrier"_s;
	bool received = false;
	QObject context;
	QObject::connect(&f.workspace->connection().backend().client(), &client::ServerClient::frameReceived, &context,
	                 [&](const proto::ServerFrame& frame) {
		                 const auto* toast = std::get_if<proto::ToastFrame>(&frame);
		                 if(toast && toast->text == marker)
		                 {
			                 received = true;
		                 }
	                 });
	f.fake.send({{u"kind"_s, u"toast"_s}, {u"level"_s, u"info"_s}, {u"text"_s, marker}});
	return QTest::qWaitFor([&] { return received; });
}

} // namespace

class TestMainWindow : public QObject
{
	Q_OBJECT

private slots:
	void initTestCase();
	void mainWindowInstantiatesFramelessAndBlocksModalWheel();
	void tileHeaderInsetsAndRoundsInsideFrameBorder();
	void splitViewQuickToggleKeepsTilesOnTheGrid();
	void splitGridSnakesAndMovesTheFocusByScreenPosition();
	void splitViewMouseDragOnATileScrollBarLeavesTheGridInPlace();
	void sidebarFolderButtonDoesNotTriggerNewSession();
	void standaloneDialogHostBlocksWheelEvents();
	void statusLineRetryTooltipShowsFullErrorWithoutWarnings();
	void emptyWorkspaceStateAndDetachTransitionCleanly();
	void tileZoomRemovesBorderRepeatsSlowTravelAndCompensatesScroll();
	void reusableConfigFormControlsInstantiateAndOperateWithoutWarnings();
	void configDialogSwitchesCategoriesEditsVisualAndJsoncAndGuardsDirtyClose();
	void configDropdownBlocksClicksOnSaveAndDiscardBeneathIt();
	void paletteAndComposerCompletionsAndShellModeOperateWithoutWarnings();
	void configControlsValidateStrictInputsAndPreserveJsonStrings();
	void configDialogSupportsOpencodeAliasesInlineRenameTopBarLockAndQuitGuard();
	void tableBlockRendersAndSelectionLeavesAboveRowsUntouched();
	void shimmerTextModelsHoverCtrlTAtomicImageAndCompletionsWork();
	void splitJumpToEndResizeBlurFadeAndSidebarDragWork();
	void sidebarSectionsCollapseExpandAndResizeWithoutOscillation();
	void composerUndoRedoSyncsAttachmentsAndHistoryAvoidsCollision();
	void composerContextMenuBlocksClicksOnTheControlsBeneathIt();
	void switchClicksWithHitPaddingInsideConfigFlickableAndResetButtonsClearFields();
	void sidebarRunningRowsReorderByLongPressDragAndPersistAcrossFrames();
	void uiZoomSettingsShortcutsResizeAndPopupsScaleCleanly();
	void sidebarVerticalSplittersResizePersistAndReset();
	void tileEnlargeKeepsResizingLayoutUntilWidthAnimationSettles();
	void zoomedTileSwitchUsesFullWidthFromFirstFrame();
	void zoomedTileSwapCanReverseAndUnzoom();
	void composerAndUserBlockHighlightImageTokensAndAgentVariantSelects();
	void splitUnfocusClampsScrollAndTileHeaderHasNoBindingLoop();
	void queueStripShowsQueuedPromptsAndCoexistsWithTileComposer();
	void attachmentFailureNeedsRejection_data();
	void attachmentFailureNeedsRejection();
	void attachmentEvictionInvalidatesOldFlight_data();
	void attachmentEvictionInvalidatesOldFlight();
	void missingAttachmentKeepsOtherImages();
	void thumbnailCachesAcrossSessionSwitchAndInvalidatesOnCacheClear();
	void lightboxNavigatesZoomsAndResets();
	void markdownPreviewOpensLightbox();
	void imageContextMenuKeepsOriginalBytes();
	void markdownPreviewQueue();
	void markdownPreviewFailureLifetime();
	void markdownPreviewSharedRetry();
	void markdownPreviewRetryScrolledAway_data();
	void markdownPreviewRetryScrolledAway();
	void markdownPreviewLightboxGuards();
	void markdownPreviewRestoresAnswerEditor();
	void markdownPreviewBlocksBackgroundActions();
	void markdownPreviewPreservesReadingDuringPaging();
	void sidebarHistoryFilterMenuAndCustomHeightCollapseWork();
	void splitViewSidebarToggleBlursFadesAndFreezesLayoutWidth();
	void backendDialogSwitchAndStatusPillActionWorkWithoutWarnings();
	void stashButtonDialogAndSplitFilterCapsuleWorkWithoutWarnings();
	void floatingBallModeExpandsAndCollapsesInSingleWindowWithoutWarnings();
	void floatingMiniComposerDismissesAndSummonsCleanly();
	void narrowSplitFilterCapsuleClampsWithoutOverlapAndUsesCollapseIcon();
	void switchingToLongSessionJumpsToEndAndScrubberJumpLoadsPage();
	void floatingBallTitleFollowsUnifiedFallbackWithoutWarnings();
	void sessionRowSubtitleShowsPeerNameOnlyWhenDistinctAndNonUrgent();
	void messagePositionPopupSteppersAndQuickButtonsJumpCleanly();
	void sessionRowTileBarMatchesTileRootColorInSplitView();
	void sessionRowSplitClickTogglesTileFocusUnlessZoomed();
	void lightboxRendersMermaidSvgWithViewportVectorRedraw();
	void diagramContextMenuUsesCurrentBackdrop();
	void mathBlockRendersFormulaAndTogglesSource();
	void watchViewZoomedTileModelChipOpensModelsDialog();
	void sidebarHistoryTouchpadActivatesScrollBarAndRefreshKeepsScrollPosition();
	void delayedToolButtonsAndComposerEscPriorityWorkCleanly();
	void customProviderModelBooleanSwitchesAndResetOperateByRealMouseClicks();
	void inlineMathRendersSvgAndFallsBackOnErrorAndThemeSwitch();
	void composerAttachmentOpensLightboxAndRemoveDoesNot();
	void configDialogGeneralDefaultModelVariantSelectsPersistsAndResets();
	void configModelDropdownClosesWhenTheTypedModelMatchesNoOption();
	void proseLinkHoverShowsTargetUrlAndMarksBlockedSchemes();
	void metaBlockAgentColorMatchesAgentPickerAndComposerTags();
	void undoRemovesTailRowsInOneBatchAndSettlesAtTheNewEnd();
	void sessionMessagesFoldRenderRichContentAndJumpToSource();
	void queueStripScrollsManyRowsWithoutDelegateHeightTwitch();
	void updateDialogSidebarBadgeSettingsAndConfigUpdateSectionWorkWithoutWarnings();
	void updateDialogCatalogOnDemandNotesPrereleaseAndPills();
	void sessionRowCloseButtonOnRow2KeepsRow1PinAndStatusStationary();
	void loadOlderKeepsTopMessageAnchoredAndDelegatesNonOverlapping();
	void floatingWindowCloseBypassesBusyGuardWhenUpdateApplying();
	void splitUnfocusedPaneAllowsInteractiveControlsWithoutFocusing();
	void splitQuestionCardKeyboardSubmissionAndFocusWork();
	void splitLongQuestionScrollsInsideCard();
	void splitComposerFitsRemainingHeight();
	void splitLocalScrollDoesNotMoveGrid();
	void floatingInactiveOrDismissedAllowsPaneInteractionWithoutSummoningComposer();
	void floatingPanelSessionsAndDialogsWorkWithoutWarnings();
	void observerModeHidesWriteControlsAndRendersWithoutWarnings();
	void compactionStreamRendersMarkdownWithoutWarnings();
	void sessionLabelsUpdateDynamicallyOnTitleChange();
	void goalInjectionRendersCollapsedAndExpandsAsMarkdownWithoutWarnings();
	void instructionsBlockRendersDedicatedPillAndExpandsAsMarkdownWithoutWarnings();
	void sessionToolGoalSectionRendersInCreateAndResumeWithoutWarnings();
	void configDialogSubscriptionBarDraftAndZeroWarnings();
	void configDelayNeverResetsTools();
	void configRuleOrderAndPrecision();
	void configFlushBeforeRepeaterRebuild();
	void configResetBranchUndoRedo();
	void configSaveExitContinuation_data();
	void configSaveExitContinuation();
	void configSaveInstallTail_data();
	void configSaveInstallTail();
	void configSaveVisualContinuation_data();
	void configSaveVisualContinuation();
	void configUnsentSaveCancelsContinuation();
	void configWrongReceiptCancelsContinuation();
	void configExtraResetNeedsConsent();
	void configRejectedSaveCancelsContinuation();
	void configReadOnlyReconnectCanQuit();
	void configJsonEditingKeepsOriginalAndSubscription();
	void configJsonFormattingPreservesTokens();
	void configJsonHighlightsEditableDocument();
	void doubleEscapeInterruptsEvenWhenConversationCardHasFocus();
	void sessionToolGoalFileChipOpensPreviewDialog();
	void goalFileDialogShowsErrorAndRetries();
	void goalFileDialogImageZoomAndEscOrder();
	void goalFileDialogWorksInReadOnlyMode();
	void restoreCardListsTheOfferUnderRunningAndEndsWhenIgnored();
	void cleanupTestCase();

private:
	struct SplitScroll;
};

void TestMainWindow::initTestCase()
{
	QQuickStyle::setStyle(u"Basic"_s);
}

void TestMainWindow::cleanupTestCase()
{
	QCoreApplication::processEvents();
	QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
}

void TestMainWindow::mainWindowInstantiatesFramelessAndBlocksModalWheel()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	QVERIFY2(warningSpy.isEmpty(), "Main.qml emitted QML warnings during instantiation");
#ifndef Q_OS_MACOS
	QVERIFY(window->flags().testFlag(Qt::FramelessWindowHint));
	QQuickItem* windowControls = findByTypePrefix(window->contentItem(), "WindowControls");
	QVERIFY(windowControls);
	QVERIFY(windowControls->isVisible());
	QQuickItem* resizeHandles = findByTypePrefix(window->contentItem(), "WindowResizeHandles");
	QVERIFY(resizeHandles);
	QVERIFY(resizeHandles->property("active").toBool());
#endif

	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QCOMPARE(tileGrid->property("topInset").toInt(), 0);

	QQuickItem* chatView = nullptr;
	QTRY_VERIFY([&] {
		chatView = findByTypePrefix(window->contentItem(), "ChatView");
		return chatView != nullptr && chatView->property("maxContentY").toReal() > chatView->property("minContentY").toReal() + 400.0;
	}());

	const qreal midY = std::round((chatView->property("minContentY").toReal() + chatView->property("maxContentY").toReal()) / 2.0);
	QMetaObject::invokeMethod(chatView, "scrollTo", Q_ARG(QVariant, midY), Q_ARG(QVariant, false));
	QCOMPARE(chatView->property("contentY").toReal(), midY);

	// Open command palette (has a scrollable PickList inside DialogHost) and send wheel events.
	f.workspace->openDialog(u"palette"_s);
	QQuickItem* paletteList = nullptr;
	QTRY_VERIFY([&] {
		QQuickItem* palette = findByTypePrefix(window->contentItem(), "CommandPalette");
		if(!palette || !palette->isVisible() || !palette->property("entered").toBool())
		{
			return false;
		}
		paletteList = findByTypePrefix(palette, "QQuickListView");
		return paletteList != nullptr
		       && paletteList->height() > 200.0
		       && paletteList->property("contentHeight").toReal() > paletteList->height();
	}());

	// 1) Scrolling on the dialog scrim must NOT reach ChatView underneath.
	const QPointF scrimPoint(12.0, 12.0);
	QWheelEvent scrimWheel(scrimPoint, window->mapToGlobal(scrimPoint), QPoint(), QPoint(0, 120),
	                       Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(window, &scrimWheel);
	QCOMPARE(chatView->property("contentY").toReal(), midY);
	// 2) Scrolling inside the palette's PickList scrolls the dialog list, still leaving ChatView untouched.
	// Wait for the open transition to settle so the panel is at its final geometry before sampling listCenter.
	QQuickItem* palette = findByTypePrefix(window->contentItem(), "CommandPalette");
	QVERIFY(palette);
	QQuickItem* panel = findByTypePrefix(palette, "QQuickRectangle");
	QVERIFY(panel);
	QTRY_VERIFY(qFuzzyCompare(panel->scale(), 1.0) && paletteList->height() >= 359.0
	            && panel->height() >= paletteList->y() + paletteList->height());
	const QPointF listCenter = paletteList->mapToScene(QPointF(paletteList->width() / 2.0, paletteList->height() / 2.0));
	QWheelEvent listWheel(listCenter, window->mapToGlobal(listCenter), QPoint(), QPoint(0, -120),
	                      Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(window, &listWheel);
	QTRY_VERIFY(paletteList->property("contentY").toReal() > 0.0);
	// 3) Opening Lightbox blocks wheel events over its scrim as well.
	f.workspace->closeDialog();
	QVariantMap img{{u"id"_s, u"img_1"_s}, {u"name"_s, u"shot.png"_s}, {u"size"_s, 1024}};
	QMetaObject::invokeMethod(chatView, "imageClicked", Q_ARG(QVariant, img));
	QQuickItem* lightbox = nullptr;
	QTRY_VERIFY([&] {
		lightbox = findByTypePrefix(window->contentItem(), "Lightbox");
		return lightbox != nullptr && lightbox->property("shown").toBool();
	}());
	QWheelEvent lightboxWheel(scrimPoint, window->mapToGlobal(scrimPoint), QPoint(), QPoint(0, 120),
	                          Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(window, &lightboxWheel);
	QCOMPARE(chatView->property("contentY").toReal(), midY);
	QVERIFY(!chatView->property("wheeling").toBool());

	// The Lightbox picture loads through the async chatimage provider: the reader thread asks,
	// the Host answers from the GUI thread. A request still in flight when the engine is
	// destroyed can never be answered (the reader thread is gone) and never deleted, which
	// LeakSanitizer reports. Let the round trip finish before the engine goes away.
	QQuickItem* lightboxPicture = findItem(lightbox, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickImage")
		       && item->property("source").toUrl().toString().contains(u"chatimage"_s);
	});
	QVERIFY(lightboxPicture);
	constexpr int imageReady = 1; // QQuickImage::Status; the header is private, values spelled out
	constexpr int imageError = 3;
	QTRY_VERIFY([&] {
		const int status = lightboxPicture->property("status").toInt();
		return status == imageReady || status == imageError;
	}());

	QVERIFY(warningSpy.isEmpty());
}

void TestMainWindow::tileHeaderInsetsAndRoundsInsideFrameBorder()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());

	QQuickItem* tile = nullptr;
	QTRY_VERIFY([&] {
		tile = findByTypePrefix(window->contentItem(), "Tile_QMLTYPE");
		return tile != nullptr && tile->width() > 100.0 && tile->height() > 100.0;
	}());

	QQuickItem* frame = nullptr;
	for(QQuickItem* child : tile->childItems())
	{
		if(QByteArray(child->metaObject()->className()).startsWith("QQuickRectangle"))
		{
			frame = child;
			break;
		}
	}
	QVERIFY(frame);

	QQuickItem* header = nullptr;
	QQuickItem* pane = findByTypePrefix(frame, "SessionPane");
	for(QQuickItem* child : frame->childItems())
	{
		if(QByteArray(child->metaObject()->className()).startsWith("QQuickRectangle"))
		{
			header = child;
			break;
		}
	}
	QVERIFY(header);
	QVERIFY(pane);

	const qreal borderWidth = 1.0;
	const qreal frameRadius = frame->property("radius").toReal();
	QCOMPARE(header->x(), borderWidth);
	QCOMPARE(header->y(), borderWidth);
	QVERIFY(qFuzzyCompare(header->width(), frame->width() - 2.0 * borderWidth));
	QCOMPARE(header->property("topLeftRadius").toReal(), frameRadius - borderWidth);
	QCOMPARE(header->property("topRightRadius").toReal(), frameRadius - borderWidth);

	QCOMPARE(pane->x(), borderWidth);
	QVERIFY(qFuzzyCompare(pane->width(), frame->width() - 2.0 * borderWidth));
	QVERIFY(qFuzzyCompare(pane->y() + pane->height(), frame->height() - borderWidth));

	// Exiting split view fades TileGrid out cleanly and hides it once opacity reaches 0.
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	f.workspace->toggleSplit();
	QTRY_VERIFY(!tileGrid->isVisible());
	QVERIFY(warningSpy.isEmpty());
}

void TestMainWindow::splitViewQuickToggleKeepsTilesOnTheGrid()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());

	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QList<QQuickItem*> tiles;
	QTRY_VERIFY([&] {
		tiles.clear();
		collectTiles(window->contentItem(), tiles);
		return tiles.size() == 1 && !tiles.first()->property("leaving").toBool() && tiles.first()->width() > 100.0;
	}());
	QTRY_VERIFY(tilesOnTheGrid(window->contentItem(), tileGrid));
	const QPointer<QQuickItem> revived = tiles.first();

	// Toggle off and on again while the exit linger still holds the rows: the tile is
	// revived in place instead of recreated.
	f.workspace->toggleSplit();
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QTRY_VERIFY([&] {
		tiles.clear();
		collectTiles(window->contentItem(), tiles);
		return tiles.size() == 1 && !tiles.first()->property("leaving").toBool();
	}());
	QVERIFY(revived != nullptr); // the same tile instance came back

	// The revived tile follows the grid again: after the window grows, its geometry settles
	// on the slot the grid computes for its place.
	window->resize(window->size() + QSize(320, 120));
	QTRY_VERIFY(tilesOnTheGrid(window->contentItem(), tileGrid));

	// Three tiles fit side by side but not in two rows: they take a third column rather than
	// scroll, and the width a tile settles its content on follows the same rule.
	f.stub.add(u"ses_c"_s, 3);
	f.stub.add(u"ses_d"_s, 4);
	f.stub.broadcastSessions();
	window->resize(1700, 600);
	QTRY_COMPARE(tileGrid->property("columns").toInt(), 3);
	QCOMPARE(tileGrid->property("rows").toInt(), 1);
	QTRY_VERIFY(tilesOnTheGrid(window->contentItem(), tileGrid));
	QTRY_VERIFY([&] {
		tiles.clear();
		collectTiles(window->contentItem(), tiles);
		return tiles.size() == 3 && std::all_of(tiles.cbegin(), tiles.cend(), [](const QQuickItem* tile) {
			return qFuzzyCompare(tile->property("stableWidth").toReal(), tile->width());
		});
	}());

	QVERIFY(warningSpy.isEmpty());
}

// Five tiles in three columns: the second row runs right to left, so that tiles of one group stay one
// run, and Alt+arrows still go by where the tiles are on screen.
void TestMainWindow::splitGridSnakesAndMovesTheFocusByScreenPosition()
{
	MainFixture f;
	f.stub.add(u"ses_c"_s, 3);
	f.stub.add(u"ses_d"_s, 4);
	f.stub.add(u"ses_e"_s, 5);
	f.stub.add(u"ses_f"_s, 6);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	window->resize(1700, 600);
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QTRY_COMPARE(tileGrid->property("columns").toInt(), 3);
	QTRY_COMPARE(tileGrid->property("rows").toInt(), 2);
	QTRY_VERIFY(tilesOnTheGrid(window->contentItem(), tileGrid));
	const auto tileOf = [&](const QString& id) -> QQuickItem* {
		QList<QQuickItem*> tiles;
		collectTiles(window->contentItem(), tiles);
		for(QQuickItem* tile : tiles)
		{
			if(tile->property("sessionId").toString() == id)
			{
				return tile;
			}
		}
		return nullptr;
	};
	QQuickItem* const b = tileOf(u"ses_b"_s);
	QQuickItem* const c = tileOf(u"ses_c"_s);
	QQuickItem* const d = tileOf(u"ses_d"_s);
	QQuickItem* const e = tileOf(u"ses_e"_s);
	QQuickItem* const last = tileOf(u"ses_f"_s);
	QVERIFY(b && c && d && e && last);
	// The first row runs left to right and the second right to left; both end at the same right edge.
	QVERIFY(b->x() < c->x() && c->x() < d->x());
	QVERIFY(last->x() < e->x());
	QVERIFY(qAbs((d->x() + d->width()) - (e->x() + e->width())) < 0.5);

	// Down from the end of the first row is the first tile of the second; left of it is the next one.
	f.workspace->focusTile(u"ses_d"_s);
	QTest::keyClick(window, Qt::Key_Down, Qt::AltModifier);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_e"_s);
	QTest::keyClick(window, Qt::Key_Left, Qt::AltModifier);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_f"_s);
	QVERIFY(warningSpy.isEmpty());
}

void TestMainWindow::splitViewMouseDragOnATileScrollBarLeavesTheGridInPlace()
{
	MainFixture f;
	f.stub.add(u"ses_c"_s, 3); // a second tile, so the grid scrolls

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(900, 460);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QQuickItem* flick = findByTypePrefix(tileGrid, "QQuickFlickable");
	QVERIFY(flick);
	QQuickItem* tileB = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* tile : tiles)
		{
			if(tile->property("sessionId").toString() == u"ses_b"_s && tile->property("arrived").toBool())
			{
				tileB = tile;
			}
		}
		return tiles.size() == 2 && tileB != nullptr && flick->property("contentHeight").toReal() > flick->height() + 150.0;
	}());

	QQuickItem* chat = findByTypePrefix(tileB, "ChatView");
	QVERIFY(chat);
	QQuickItem* scrollBar = findItem(chat, [](QQuickItem* item) { return item->objectName() == u"chatScrollBar"_s; });
	QVERIFY(scrollBar);
	QQuickItem* handle = findByTypePrefix(scrollBar, "ScrollHandle");
	QVERIFY(handle);
	QTRY_VERIFY(handle->height() > 2.0 && qAbs(scrollBar->property("displayFraction").toReal() - 1.0) < 0.001);
	QTRY_VERIFY(chat->property("contentY").toReal() > chat->property("minContentY").toReal() + 200.0);

	// Away from both ends, so the grid could follow a drag either way.
	constexpr qreal GridY = 100.0;
	flick->setProperty("contentY", GridY);
	const qreal chatEndY = chat->property("contentY").toReal();

	const QPoint grab = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, grab);
	for(const int distance : {30, 60, 90}) // several moves past the drag threshold
	{
		QTest::mouseMove(window, grab - QPoint(0, distance));
	}
	QVERIFY(scrollBar->property("pressed").toBool());
	QCOMPARE(flick->property("contentY").toReal(), GridY);
	QVERIFY(chat->property("contentY").toReal() < chatEndY - 100.0);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, grab - QPoint(0, 90));
	QCOMPARE(flick->property("contentY").toReal(), GridY);

	// Touch swipes and the wheel still scroll the grid, here from its left padding.
	const QPoint padding = flick->mapToScene(QPointF(tileGrid->property("padding").toInt() / 2.0, flick->height() / 2.0)).toPoint();
	const std::unique_ptr<QPointingDevice> touchScreen(QTest::createTouchDevice());
	QTest::touchEvent(window, touchScreen.get()).press(0, padding, window);
	// Qt Quick merges the touch moves of one frame: move on, frame by frame, until the grid follows.
	int swipe = 0;
	QTRY_VERIFY([&] {
		swipe += 30;
		QTest::touchEvent(window, touchScreen.get()).move(0, padding - QPoint(0, swipe), window);
		return flick->property("contentY").toReal() > GridY;
	}());
	QTest::touchEvent(window, touchScreen.get()).release(0, padding - QPoint(0, swipe), window);
	QTRY_VERIFY(!flick->property("moving").toBool());

	const qreal swipedY = flick->property("contentY").toReal();
	QWheelEvent wheelUp(padding, window->mapToGlobal(QPointF(padding)), QPoint(), QPoint(0, 120),
	                    Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(window, &wheelUp);
	QTRY_VERIFY(flick->property("contentY").toReal() < swipedY);

	QVERIFY2(warningSpy.isEmpty(), "Split view scroll gestures emitted QML warnings");
}

void TestMainWindow::sidebarFolderButtonDoesNotTriggerNewSession()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	QQuickItem* sidebar = findByTypePrefix(window->contentItem(), "Sidebar");
	QVERIFY(sidebar);
	QQuickItem* folderButton = findItem(sidebar, [](QQuickItem* item) {
		return item->property("iconName").toString() == u"folder-open"_s;
	});
	QQuickItem* newButton = findItem(sidebar, [](QQuickItem* item) {
		return item->objectName() == u"sidebarNewSessionButton"_s;
	});
	QVERIFY(newButton);
	QQuickItem* newPill = findItem(newButton, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickRectangle")
		       && qFuzzyCompare(item->property("radius").toReal(), 18.0);
	});
	QVERIFY(folderButton);
	QVERIFY(newPill);
	const QColor baseColor = newPill->property("color").value<QColor>();

	const auto createCount = [&] {
		int count = 0;
		for(const QJsonObject& req : f.fake.requests())
		{
			if(req.value(u"op"_s).toString() == u"create_session"_s)
			{
				++count;
			}
		}
		return count;
	};

	QSignalSpy folderSpy(f.workspace.get(), &Workspace::newSessionFolderRequested);
	const QPoint folderCenter = folderButton->mapToScene(QPointF(folderButton->width() / 2.0, folderButton->height() / 2.0)).toPoint();
	const QPoint newCenter = newPill->mapToScene(QPointF(newPill->width() / 2.0, newPill->height() / 2.0)).toPoint();

	// Hovering the adjacent folder button must not light up the new-session pill.
	QTest::mouseMove(window, folderCenter);
	QTest::qWait(80);
	QCOMPARE(newPill->property("color").value<QColor>(), baseColor);

	// Hovering and clicking the new-session pill lights it up and creates one session.
	QTest::mouseMove(window, newCenter);
	QTRY_VERIFY(newPill->property("color").value<QColor>() != baseColor);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, newCenter);
	QTRY_COMPARE(createCount(), 1);

	// Clicking the folder button opens the folder picker without creating an extra session.
	QTest::mouseMove(window, folderCenter);
	QTRY_COMPARE(newPill->property("color").value<QColor>(), baseColor);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, folderCenter);
	QTRY_COMPARE(folderSpy.count(), 1);
	QCOMPARE(createCount(), 1);
	for(QObject* child : window->children())
	{
		if(QByteArray(child->metaObject()->className()).contains("FolderDialog"))
		{
			QMetaObject::invokeMethod(child, "close");
		}
	}

	QVERIFY(warningSpy.isEmpty());
}

void TestMainWindow::standaloneDialogHostBlocksWheelEvents()
{
	MainFixture f;

	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QQuickWindow window;
	window.resize(800, 600);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQmlComponent chatComponent(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(chatComponent.isReady(), qPrintable(chatComponent.errorString()));
	std::unique_ptr<QObject> chatObj(chatComponent.create());
	auto* chat = qobject_cast<QQuickItem*>(chatObj.get());
	QVERIFY(chat);
	chat->setParentItem(window.contentItem());
	chat->setWidth(800);
	chat->setHeight(600);
	chat->setProperty("model", QVariant::fromValue<QObject*>(f.workspace->current()->blocks()));

	QTRY_VERIFY(chat->property("maxContentY").toReal() > chat->property("minContentY").toReal() + 300.0);
	const qreal midY = std::round((chat->property("minContentY").toReal() + chat->property("maxContentY").toReal()) / 2.0);
	QMetaObject::invokeMethod(chat, "scrollTo", Q_ARG(QVariant, midY), Q_ARG(QVariant, false));
	QCOMPARE(chat->property("contentY").toReal(), midY);

	QQmlComponent hostComponent(&engine, QUrl(u"qrc:/qt/qml/RefGui/DialogHost.qml"_s));
	QVERIFY2(hostComponent.isReady(), qPrintable(hostComponent.errorString()));
	std::unique_ptr<QObject> hostObj(hostComponent.create());
	auto* host = qobject_cast<QQuickItem*>(hostObj.get());
	QVERIFY(host);
	host->setParentItem(window.contentItem());
	host->setWidth(800);
	host->setHeight(600);

	f.workspace->openDialog(u"help"_s);
	QTRY_VERIFY(host->isVisible());

	const QPointF scrimPoint(20.0, 20.0);
	QWheelEvent wheel(scrimPoint, window.mapToGlobal(scrimPoint), QPoint(), QPoint(0, 120),
	                  Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &wheel);
	QCOMPARE(chat->property("contentY").toReal(), midY);
	QVERIFY(!chat->property("wheeling").toBool());

	chat->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestMainWindow::statusLineRetryTooltipShowsFullErrorWithoutWarnings()
{
	MainFixture f;

	const QString fullError = u"Upstream provider returned HTTP 429 rate limit exceeded for deployment gpt-5 with a very long diagnostic payload that would overflow a single tooltip line without wrapping.\nSecond line: retry after 12 seconds."_s;
	QJsonObject retryInfo = sessionInfoJson(u"ses_a"_s, {.title = u"Session ses_a"_s, .createdAt = 1, .state = u"retrying"_s, .attached = 1});
	retryInfo[u"status"_s] = QJsonObject{{u"state"_s, u"retrying"_s},
	                                     {u"attempt"_s, 2},
	                                     {u"next_at"_s, QDateTime::currentMSecsSinceEpoch() + 10000},
	                                     {u"error"_s, fullError}};
	retryInfo[u"context"_s] = QJsonObject{{u"used"_s, 1234},
	                                      {u"max"_s, 200000},
	                                      {u"recommend"_s, 150000},
	                                      {u"auto"_s, 180000}};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s},
	                                      {u"info"_s, retryInfo}}}});
	QTRY_COMPARE(f.workspace->current()->activity(), u"retrying"_s);
	QCOMPARE(f.workspace->current()->retryError(), fullError);
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QQuickWindow window;
	window.resize(800, 200);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/StatusLine.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QVariantMap initialProps{{u"session"_s, QVariant::fromValue<QObject*>(f.workspace->current())}};
	std::unique_ptr<QObject> created(component.createWithInitialProperties(initialProps));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* line = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(line);
	line->setParentItem(window.contentItem());
	line->setWidth(600);
	line->setY(100);

	QObject* retryTip = nullptr;
	QQuickItem* retryText = findItem(line, [&retryTip](QQuickItem* item) {
		if(!QByteArray(item->metaObject()->className()).startsWith("QQuickText"))
		{
			return false;
		}
		for(QObject* child : item->children())
		{
			if(QByteArray(child->metaObject()->className()).startsWith("PlainToolTip"))
			{
				retryTip = child;
				return true;
			}
		}
		return false;
	});
	QVERIFY(retryText);
	QVERIFY(retryTip);
	QCOMPARE(retryTip->property("text").toString(), fullError);

	// Show the tooltip at the retry text and verify width capping and zero binding loop warnings.
	retryTip->setProperty("delay", 0);
	retryTip->setProperty("visible", true);
	QTRY_VERIFY(retryTip->property("opened").toBool());
	const qreal maxContentWidth = retryTip->property("maxContentWidth").toReal();
	const qreal padX = retryTip->property("padX").toReal();
	const qreal uiScale = retryTip->property("uiScale").toReal();
	QVERIFY(retryTip->property("width").toReal() <= (maxContentWidth + 2.0 * padX) * uiScale + 0.5);
	QCOMPARE(retryTip->property("text").toString(), fullError);

	QObject* contextTip = nullptr;
	findItem(line, [&contextTip](QQuickItem* item) {
		for(QObject* child : item->children())
		{
			if(QByteArray(child->metaObject()->className()).startsWith("PlainToolTip")
			   && child->property("text").toString().startsWith(u"Context:"_s))
			{
				contextTip = child;
				return true;
			}
		}
		return false;
	});
	QVERIFY(contextTip);
	const QString contextTipText = contextTip->property("text").toString();
	QVERIFY(!contextTipText.contains(u"%1"_s));
	QVERIFY(!contextTipText.contains(u"%2"_s));
	QVERIFY(!contextTipText.contains(u"%3"_s));
	QVERIFY(!contextTipText.contains(u"%4"_s));
	QVERIFY(contextTipText.contains(u"1.2k"_s));
	QVERIFY(contextTipText.contains(u"200.0k"_s));

	QQuickItem* contextBar = findItem(line, [](QQuickItem* item) { return item->objectName() == u"contextBar"_s; });
	QQuickItem* recommendTick = findItem(line, [](QQuickItem* item) { return item->objectName() == u"contextRecommendTick"_s; });
	QQuickItem* autoTick = findItem(line, [](QQuickItem* item) { return item->objectName() == u"contextAutoTick"_s; });
	QVERIFY(contextBar && recommendTick && autoTick);
	QVERIFY(recommendTick->isVisible());
	QVERIFY(autoTick->isVisible());
	const qreal expectedRecX = std::max(0.0, std::min(contextBar->width() - recommendTick->width(),
	                                                  contextBar->width() * (150000.0 / 200000.0) - recommendTick->width() / 2.0));
	const qreal expectedAutoX = std::max(0.0, std::min(contextBar->width() - autoTick->width(),
	                                                   contextBar->width() * (180000.0 / 200000.0) - autoTick->width() / 2.0));
	QVERIFY(qFuzzyCompare(recommendTick->x(), expectedRecX));
	QVERIFY(qFuzzyCompare(autoTick->x(), expectedAutoX));
	QVERIFY(recommendTick->x() < autoTick->x());

	// Thresholds of 0 or >= max hide the ticks.
	retryInfo[u"context"_s] = QJsonObject{{u"used"_s, 1234}, {u"max"_s, 200000}, {u"recommend"_s, 0}, {u"auto"_s, 200000}};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, retryInfo}}}});
	QTRY_COMPARE(f.workspace->current()->contextRecommend(), qint64(0));
	QCOMPARE(f.workspace->current()->contextAuto(), qint64(200000));
	QVERIFY(!recommendTick->isVisible());
	QVERIFY(!autoTick->isVisible());

	retryInfo[u"context"_s] = QJsonObject{{u"used"_s, 1234}, {u"max"_s, 200000}, {u"recommend"_s, 250000}, {u"auto"_s, 0}};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, retryInfo}}}});
	QTRY_COMPARE(f.workspace->current()->contextRecommend(), qint64(250000));
	QVERIFY(!recommendTick->isVisible());
	QVERIFY(!autoTick->isVisible());

	QVERIFY2(warningSpy.isEmpty(), "StatusLine / PlainToolTip emitted QML warnings");
}

void TestMainWindow::emptyWorkspaceStateAndDetachTransitionCleanly()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	const auto findText = [window](const QString& expected) {
		return findItem(window->contentItem(), [&expected](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("QQuickText")
			       && item->property("text").toString() == expected;
		});
	};
	QQuickItem* emptyTitle = findText(u"No session open"_s);
	QVERIFY(emptyTitle);
	QVERIFY(!emptyTitle->isVisible());
	QVERIFY(window->property("shown").value<QObject*>() != nullptr);

	// Detaching current session crossfades window.shown to null and reveals the empty state.
	f.workspace->detachCurrent();
	QTRY_VERIFY(window->property("shown").isNull() || window->property("shown").value<QObject*>() == nullptr);
	QTRY_VERIFY(emptyTitle->isVisible());
	QQuickItem* newInFolderButton = findText(u"New session in folder…"_s);
	QVERIFY(newInFolderButton && newInFolderButton->isVisible());
	QVERIFY(findText(u"work · /work"_s) != nullptr);
	QVERIFY2(warningSpy.isEmpty(), "Empty Workspace State / detachCurrent emitted QML warnings");
}

void TestMainWindow::tileZoomRemovesBorderRepeatsSlowTravelAndCompensatesScroll()
{
	MainFixture f;
	for(int i = 0; i < 5; ++i)
	{
		f.stub.add(u"ses_extra_%1"_s.arg(i), 10 + i);
	}

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(900, 460);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QQuickItem* flick = findByTypePrefix(tileGrid, "QQuickFlickable");
	QVERIFY(flick);
	QQuickItem* tileB = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("sessionId").toString() == u"ses_b"_s && candidate->width() > 100.0)
			{
				tileB = candidate;
			}
		}
		return tileB != nullptr && flick->property("contentHeight").toReal() > flick->height() + 100.0;
	}());

	flick->setProperty("contentY", 100.0);
	QCOMPARE(flick->property("contentY").toReal(), 100.0);

	// 1st zoom: travelling is true immediately (Motion.slow = 480ms), zoomed pane fills viewport at (0, 0) without 1px border inset.
	f.workspace->zoomTile(u"ses_b"_s);
	QVERIFY(tileB->property("travelling").toBool());
	QCOMPARE(tileB->property("travelDuration").toInt(), 480);
	QQuickItem* pane = findByTypePrefix(tileB, "SessionPane");
	QVERIFY(pane);
	QTRY_VERIFY(qFuzzyCompare(tileB->width(), tileGrid->width()) && qFuzzyCompare(tileB->height(), tileGrid->height()));
	const QPointF viewportOrigin = tileB->mapToItem(tileGrid, QPointF(0.0, 0.0));
	QVERIFY(qAbs(viewportOrigin.x()) < 0.5 && qAbs(viewportOrigin.y()) < 0.5);
	QCOMPARE(pane->x(), 0.0);
	QTRY_COMPARE(pane->y(), 0.0);
	QVERIFY(qFuzzyCompare(pane->width(), tileGrid->width()));
	QVERIFY(qFuzzyCompare(pane->height(), tileGrid->height()));
	QCOMPARE(flick->property("contentY").toReal(), 100.0);

	// Unzoom preserves scroll offset and settles travelling back to false.
	f.workspace->unzoom();
	QVERIFY(tileB->property("travelling").toBool());
	QTRY_VERIFY_WITH_TIMEOUT(!tileB->property("travelling").toBool(), 2000);
	QCOMPARE(flick->property("contentY").toReal(), 100.0);

	// 2nd zoom: declarative travelling binding still activates immediately (Motion.slow = 480ms).
	f.workspace->zoomTile(u"ses_b"_s);
	QVERIFY(tileB->property("travelling").toBool());
	QCOMPARE(tileB->property("travelDuration").toInt(), 480);
	QTRY_VERIFY(qFuzzyCompare(tileB->width(), tileGrid->width()));

	// Leaving split view while zoomed hands over cleanly to ses_b in single view.
	f.workspace->toggleSplit();
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	QCOMPARE(window->property("shown").value<QObject*>(), f.workspace->session(u"ses_b"_s));
	QTRY_VERIFY(!tileGrid->isVisible());
	QVERIFY2(warningSpy.isEmpty(), "Tile zoom / handover emitted QML warnings");
}

void TestMainWindow::reusableConfigFormControlsInstantiateAndOperateWithoutWarnings()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QQuickWindow window;
	window.resize(900, 900);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQmlComponent component(&engine);
	component.setData(R"qml(
		import QtQuick
		import RefGui
		Column {
			id: root
			width: Theme.configDialogWidth
			spacing: 8
			readonly property int configWidth: Theme.configDialogWidth
			Icon { name: "plus"; size: 16 }
			Icon { name: "retry"; size: 20 }
			Icon { name: "eye"; size: 16 }
			Icon { name: "eye-off"; size: 16 }
			FormRow {
				label: "Auto resize"
				description: "Resize pasted images"
				badge: "ref"
				controlWidth: 0
				Switch { id: sw; objectName: "sw"; checked: true; accessibleName: "Auto resize" }
			}
			FormRow {
				label: "Default model"
				SelectField {
					id: sel
					objectName: "sel"
					width: parent.width
					editable: true
					clearable: true
					options: [{ label: "Claude Sonnet", value: "anthropic/claude-sonnet-4-5" }]
					value: "anthropic/claude-sonnet-4-5"
				}
			}
			FormRow {
				label: "API key"
				SecretField {
					id: sec
					objectName: "sec"
					width: parent.width
					text: "{env:OPENAI_API_KEY}"
					envStatus: ({ OPENAI_API_KEY: true, MISSING_KEY: false })
				}
			}
			FormRow {
				label: "Max delay"
				NumberField {
					id: num
					objectName: "num"
					width: parent.width
					minimum: 0
					maximum: 3600
					step: 10
					suffix: "s"
					value: 600
				}
			}
			FormRow {
				label: "System prompt"
				stacked: true
				showReset: true
				MultilineField {
					id: multi
					objectName: "multi"
					width: parent.width
					monospace: true
					placeholderText: "Prompt…"
					text: "Line 1\nLine 2"
				}
			}
			FormRow {
				label: "Command"
				stacked: true
				StringListEditor {
					id: strList
					objectName: "strList"
					allowCommandSplit: true
					monospace: true
					values: ["npx", "-y"]
				}
			}
			FormRow {
				label: "Headers"
				stacked: true
				KeyValueEditor {
					id: kv
					objectName: "kv"
					envStatus: ({ TEAM_TOKEN: false })
					entries: [{ key: "Authorization", value: "Bearer {env:TEAM_TOKEN}" }]
				}
			}
			FormRow {
				label: "Permissions"
				stacked: true
				PermissionRulesEditor {
					id: perms
					objectName: "perms"
					allowInherit: true
				}
			}
			FormRow {
				label: "Agent color"
				stacked: true
				ColorSwatchPicker {
					id: swatch
					objectName: "swatch"
					value: "purple"
				}
			}
		}
	)qml", QUrl(u"qrc:/qt/qml/RefGui/TestControls.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* root = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(root);
	root->setParentItem(window.contentItem());
	QCOMPARE(root->property("configWidth").toInt(), 860);

	auto* secret = root->findChild<QQuickItem*>(u"sec"_s);
	QVERIFY(secret);
	QVERIFY(secret->property("isInterpolated").toBool());
	QVERIFY(secret->property("showEnvBadge").toBool());
	QVERIFY(secret->property("envAllSet").toBool());
	secret->setProperty("text", u"{env:MISSING_KEY}"_s);
	QVERIFY(secret->property("showEnvBadge").toBool());
	QVERIFY(!secret->property("envAllSet").toBool());
	secret->setProperty("text", u"sk-literal-secret"_s);
	QVERIFY(!secret->property("isInterpolated").toBool());
	QVERIFY(secret->property("showEyeButton").toBool());

	auto* num = root->findChild<QQuickItem*>(u"num"_s);
	QVERIFY(num);
	QMetaObject::invokeMethod(num, "stepBy", Q_ARG(QVariant, 1));
	QCOMPARE(num->property("value").toInt(), 610);

	auto* strList = root->findChild<QQuickItem*>(u"strList"_s);
	QVERIFY(strList);
	QVariant splitTokens;
	QMetaObject::invokeMethod(strList, "splitCommandLine", Q_RETURN_ARG(QVariant, splitTokens), Q_ARG(QVariant, u"node \"my script.js\" --flag"_s));
	QCOMPARE(splitTokens.toStringList(), (QStringList{u"node"_s, u"my script.js"_s, u"--flag"_s}));

	auto* perms = root->findChild<QQuickItem*>(u"perms"_s);
	QVERIFY(perms);
	const QVariantMap permInput{{u"bash"_s, QVariantMap{{u"*"_s, u"ask"_s}, {u"git diff*"_s, u"allow"_s}}}, {u"delete"_s, u"deny"_s}};
	QMetaObject::invokeMethod(perms, "loadFromValue", Q_ARG(QVariant, permInput));
	QCOMPARE(perms->property("mode").toString(), u"rules"_s);
	QVariant roundTripped;
	QMetaObject::invokeMethod(perms, "toValue", Q_RETURN_ARG(QVariant, roundTripped));
	QCOMPARE(roundTripped.toMap().value(u"delete"_s).toString(), u"deny"_s);
	QCOMPARE(roundTripped.toMap().value(u"bash"_s).toMap().value(u"git diff*"_s).toString(), u"allow"_s);

	auto* swatch = root->findChild<QQuickItem*>(u"swatch"_s);
	QVERIFY(swatch);
	QMetaObject::invokeMethod(swatch, "selectColor", Q_ARG(QVariant, u"#ff8800"_s));
	QCOMPARE(swatch->property("value").toString(), u"#ff8800"_s);
	QVERIFY(swatch->property("isValidSpec").toBool());

	QCoreApplication::processEvents();
	QVERIFY2(warningSpy.isEmpty(), "Reusable config form controls emitted QML warnings");
}

void TestMainWindow::configDialogSwitchesCategoriesEditsVisualAndJsoncAndGuardsDirtyClose()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->commands()->run(u"config"_s);
	QCOMPARE(f.workspace->dialog(), u"config"_s);

	QQuickItem* configDialog = nullptr;
	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	QCOMPARE(f.workspace->configEditor()->selectedFile(), u"ref.json"_s);
	QCOMPARE(f.workspace->configEditor()->mode(), u"visual"_s);

	// Walk all 6 visual categories to verify every section instantiates cleanly with zero QML warnings.
	for(const QString& cat : {u"providers"_s, u"agents"_s, u"permissions"_s, u"mcp"_s, u"commands"_s, u"general"_s})
	{
		QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, cat));
		QCoreApplication::processEvents();
	}
	QVERIFY2(warningSpy.isEmpty(), "Switching ConfigDialog categories emitted QML warnings");

	// Unmodified Visual -> JSON preserves raw JSONC comments verbatim.
	QVERIFY(f.workspace->configEditor()->setMode(u"json"_s));
	auto* rawEditor = findByName(configDialog, u"configRawJsonEditor"_s);
	QVERIFY(rawEditor);
	QVERIFY(rawEditor->property("text").toString().contains(u"// Keep user header comment"_s));
	QVERIFY(f.workspace->configEditor()->setMode(u"visual"_s));

	// Add Anthropic provider preset and verify dirty guard blocks accidental close.
	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"providers"_s));
	QCoreApplication::processEvents();
	auto* presetBtn = findByName(configDialog, u"presetProvider_anthropic"_s);
	QVERIFY(presetBtn);
	QMetaObject::invokeMethod(presetBtn, "clicked");
	QVERIFY(f.workspace->configEditor()->isDirty());

	QMetaObject::invokeMethod(configDialog, "requestClose");
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	auto* dirtyBar = findByName(configDialog, u"configDirtyConfirmBar"_s);
	QVERIFY(dirtyBar && dirtyBar->isVisible());
	configDialog->setProperty("pendingDirtyAction", QVariant());
	QVERIFY(!dirtyBar->isVisible());

	// Switch to JSON mode: new provider preset and untouched extraFutureSetting are both present.
	QVERIFY(f.workspace->configEditor()->setMode(u"json"_s));
	QVERIFY(rawEditor->property("text").toString().contains(u"\"anthropic\""_s));
	QVERIFY(rawEditor->property("text").toString().contains(u"\"extraFutureSetting\""_s));

	// Broken JSONC shows parse error banner and blocks Visual mode until fixed/discarded.
	rawEditor->setProperty("text", u"{ broken json "_s);
	QVERIFY(!f.workspace->configEditor()->parseError().isEmpty());
	auto* parseBanner = findByName(configDialog, u"configParseErrorBanner"_s);
	QVERIFY(parseBanner && parseBanner->isVisible());
	QVERIFY(!f.workspace->configEditor()->setMode(u"visual"_s));

	// Discard restores clean baseline (including header comment), switch back to Visual, set $name, Save, and Close.
	f.workspace->configEditor()->discard();
	QVERIFY(!f.workspace->configEditor()->isDirty());
	QVERIFY(f.workspace->configEditor()->parseError().isEmpty());
	QVERIFY(rawEditor->property("text").toString().contains(u"// Keep user header comment"_s));
	QVERIFY(f.workspace->configEditor()->setMode(u"visual"_s));
	f.workspace->configEditor()->setStringAt({u"$name"_s}, u"Main Profile"_s);
	QVERIFY(f.workspace->configEditor()->isDirty());
	QMetaObject::invokeMethod(configDialog, "triggerSave");
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QTRY_VERIFY(!f.workspace->configEditor()->isDirty());
	QVERIFY(f.stub.savedConfigRawText().contains(u"\"$name\": \"Main Profile\""_s));
	QVERIFY(f.stub.savedConfigRawText().contains(u"\"extraFutureSetting\""_s));
	QMetaObject::invokeMethod(configDialog, "requestClose");
	QCOMPARE(f.workspace->dialog(), QString());
	QVERIFY2(warningSpy.isEmpty(), "ConfigDialog operations emitted QML warnings");
}

void TestMainWindow::configDropdownBlocksClicksOnSaveAndDiscardBeneathIt()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->commands()->run(u"config"_s);
	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	// Unsaved edits enable Discard and arm the close guard.
	f.workspace->configEditor()->setStringAt({u"$name"_s}, u"Unsaved Edit"_s);
	QVERIFY(f.workspace->configEditor()->isDirty());

	QQuickItem* profileSelect = findByName(configDialog, u"configProfileSelect"_s);
	QVERIFY(profileSelect);
	QTRY_VERIFY(profileSelect->property("enabled").toBool());
	QObject* dropdown = nullptr;
	for(QObject* ch : profileSelect->children())
	{
		if(ch->objectName() == u"selectPopup"_s)
		{
			dropdown = ch;
			break;
		}
	}
	QVERIFY(dropdown);
	const auto openDropdown = [&] {
		QMetaObject::invokeMethod(profileSelect, "openPopup");
		return dropdown->property("opened").toBool();
	};
	const auto centerOf = [](QQuickItem* item) {
		return item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint();
	};
	// A click on a control outside the dropdown closes it; the control must not react.
	const auto clickOutsideDropdown = [&](QQuickItem* item) {
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, centerOf(item));
	};
	const auto dropdownClosed = [&] {
		return !dropdown->property("opened").toBool();
	};

	// The dropdown ends above the footer, so Save and Discard there lie outside it.
	QQuickItem* saveBtn = findByName(configDialog, u"configSaveButton"_s);
	QQuickItem* discardBtn = findByName(configDialog, u"configDiscardButton"_s);
	QVERIFY(saveBtn && discardBtn);
	QVERIFY(saveBtn->isEnabled() && discardBtn->isEnabled());
	QTRY_VERIFY(openDropdown());
	clickOutsideDropdown(saveBtn);
	QTRY_VERIFY(dropdownClosed());
	QVERIFY(!f.workspace->configEditor()->isSaving());

	QTRY_VERIFY(openDropdown());
	clickOutsideDropdown(discardBtn);
	QTRY_VERIFY(dropdownClosed());
	QVERIFY(f.workspace->configEditor()->isDirty());

	// The dirty guard bar continues a pending action; its buttons must not fire either.
	QMetaObject::invokeMethod(configDialog, "requestClose");
	QVERIFY(configDialog->property("pendingDirtyAction").isValid());
	QQuickItem* dirtyDiscardBtn = findByName(configDialog, u"configDirtyDiscardButton"_s);
	QQuickItem* dirtySaveBtn = findByName(configDialog, u"configDirtySaveButton"_s);
	QVERIFY(dirtyDiscardBtn && dirtySaveBtn);
	QTRY_VERIFY(dirtyDiscardBtn->isEnabled() && dirtySaveBtn->isEnabled());

	QTRY_VERIFY(openDropdown());
	clickOutsideDropdown(dirtyDiscardBtn);
	QTRY_VERIFY(dropdownClosed());
	QVERIFY(configDialog->property("pendingDirtyAction").isValid());
	QVERIFY(f.workspace->configEditor()->isDirty());
	QCOMPARE(f.workspace->dialog(), u"config"_s);

	QTRY_VERIFY(openDropdown());
	clickOutsideDropdown(dirtySaveBtn);
	QTRY_VERIFY(dropdownClosed());
	QVERIFY(configDialog->property("pendingDirtyAction").isValid());
	QVERIFY(!f.workspace->configEditor()->isSaving());

	// The dropdown itself still takes its clicks: the first option is picked.
	QTRY_VERIFY(openDropdown());
	QQuickItem* optionList = findByTypePrefix(dropdown->property("contentItem").value<QQuickItem*>(), "QQuickListView");
	QVERIFY(optionList);
	const qreal optionRowHeight = profileSelect->property("optionRowHeight").toReal();
	QTRY_VERIFY(optionList->property("contentHeight").toReal() >= optionRowHeight);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  optionList->mapToScene(QPointF(optionList->width() / 2.0, optionRowHeight / 2.0)).toPoint());
	QTRY_VERIFY(dropdownClosed());
	QCOMPARE(f.stub.saveConfigCalls(), 0);
	QVERIFY2(warningSpy.isEmpty(), "Config dropdown modality emitted QML warnings");
}

void TestMainWindow::paletteAndComposerCompletionsAndShellModeOperateWithoutWarnings()
{
	MainFixture f;
	QTRY_COMPARE(f.workspace->config()->agents().size(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	// 1) CommandPalette: choosing "cd" opens CdDialog directly; choosing "custom:review" enters askingArgument, and Esc returns to list.
	f.workspace->openDialog(u"palette"_s);
	QQuickItem* palette = nullptr;
	QTRY_VERIFY([&] {
		palette = findByTypePrefix(window->contentItem(), "CommandPalette");
		return palette != nullptr && palette->isVisible() && palette->property("entered").toBool();
	}());
	const QVariantMap cdCmd{{u"commandId"_s, u"cd"_s}, {u"title"_s, u"Change dir"_s}, {u"hint"_s, u"[DIR]"_s}};
	QMetaObject::invokeMethod(palette, "choose", Q_ARG(QVariant, cdCmd));
	QCOMPARE(f.workspace->dialog(), u"cd"_s);
	QTRY_VERIFY(!f.stub.listDirsRequests().isEmpty());
	QCOMPARE(f.stub.listDirsRequests().last().value(u"cwd"_s).toString(), u"/work"_s);
	QCOMPARE(f.stub.listDirsRequests().last().value(u"include_files"_s).toBool(), false);
	f.workspace->closeDialog();
	QTRY_VERIFY(findByTypePrefix(window->contentItem(), "CommandPalette") == nullptr);

	// ExportDialog passes session cwd and includeFiles: true to PathField.
	f.workspace->commands()->run(u"export"_s);
	QCOMPARE(f.workspace->dialog(), u"export"_s);
	QTRY_VERIFY([&] {
		const auto reqs = f.stub.listDirsRequests();
		return !reqs.isEmpty() && reqs.last().value(u"include_files"_s).toBool();
	}());
	QCOMPARE(f.stub.listDirsRequests().last().value(u"cwd"_s).toString(), u"/work"_s);
	f.workspace->closeDialog();

	// CommandPalette Esc while askingArgument returns to command list instead of closing palette.
	f.workspace->openDialog(u"palette"_s);
	palette = nullptr;
	QTRY_VERIFY([&] {
		palette = findByTypePrefix(window->contentItem(), "CommandPalette");
		return palette != nullptr && palette->isVisible() && palette->property("entered").toBool();
	}());
	const QVariantMap reviewCmd{{u"commandId"_s, u"custom:review"_s}, {u"title"_s, u"Review diff"_s}, {u"hint"_s, u"[args]"_s}};
	QMetaObject::invokeMethod(palette, "choose", Q_ARG(QVariant, reviewCmd));
	QVERIFY(palette->property("askingArgument").toBool());
	QQuickItem* paletteInput = findByTypePrefix(palette, "QQuickTextInput");
	QVERIFY(paletteInput);
	paletteInput->forceActiveFocus();
	QTRY_VERIFY(paletteInput->hasActiveFocus());
	QTest::keyClick(window, Qt::Key_Escape);
	QVERIFY(!palette->property("askingArgument").toBool());
	QCOMPARE(f.workspace->dialog(), u"palette"_s);
	f.workspace->closeDialog();
	QCOMPARE(f.workspace->dialog(), QString());

	// 2) Composer: unknown single-token /modles warns once (no duplicate toast) and keeps draft.
	QQuickItem* composerItem = findByTypePrefix(window->contentItem(), "Composer");
	QVERIFY(composerItem);
	QMetaObject::invokeMethod(composerItem, "focusInput");
	QSignalSpy toastSpy(f.workspace.get(), &Workspace::toastRequested);
	auto* composerModel = f.workspace->current()->composer();
	composerModel->edit(u"/modles"_s, 7);
	QMetaObject::invokeMethod(composerItem, "submit");
	QCOMPARE(toastSpy.count(), 1);
	QVERIFY(toastSpy.first().at(1).toString().contains(u"/models"_s));
	QCOMPARE(composerModel->text(), u"/modles"_s);
	composerModel->clearDraft();

	// 3) `!` shell mode: Tab and Backtab never cycle agent; unnavigated Enter runs free-form typed command directly.
	QMetaObject::invokeMethod(composerItem, "focusInput");
	QTRY_VERIFY(window->activeFocusItem() != nullptr && window->activeFocusItem()->hasActiveFocus());
	composerModel->edit(u"!"_s, 1);
	QVERIFY(composerModel->shellMode());
	QTest::keyClick(window, Qt::Key_Tab);
	QCOMPARE(f.stub.setAgentCalls(), 0);
	QTRY_VERIFY(composerModel->completions()->rowCount() > 0);
	QTest::keyClick(window, Qt::Key_Backtab, Qt::ShiftModifier);
	QCOMPARE(f.stub.setAgentCalls(), 0);

	composerModel->edit(u"ca"_s, 2);
	QQuickItem* popup = findByTypePrefix(composerItem, "CompletionPopup");
	QVERIFY(popup);
	QTRY_VERIFY(popup->property("open").toBool());
	QVERIFY(!popup->property("explicitlySelected").toBool());
	QTest::keyClick(window, Qt::Key_Return); // free-form Enter submits "ca", NOT "cargo "!
	QTRY_COMPARE(f.stub.shellCommands(), (QStringList{u"ca"_s}));
	QVERIFY(!composerModel->shellMode());

	// 4) Switching between completion kinds and clearing draft emits zero warnings.
	composerModel->edit(u"/agent "_s, 7);
	QTRY_VERIFY(popup->property("open").toBool() && popup->property("kind").toString() == u"argument"_s && popup->property("count").toInt() >= 2);
	composerModel->edit(u"/mo"_s, 3);
	QTRY_VERIFY(popup->property("open").toBool() && popup->property("kind").toString() == u"command"_s);
	composerModel->edit(u"@"_s, 1);
	QCOMPARE(popup->property("kind").toString(), u"file"_s);
	composerModel->clearDraft();
	QTRY_VERIFY(!popup->property("open").toBool() && popup->property("kind").toString() == u"none"_s);

	// 5) CompletionPopup handles non-monospace rows, empty icons, and modelReset while open without QML warnings.
	{
		refgui::composer::CompletionItemModel itemModel;
		itemModel.setEntries({
			{.value = u"plain"_s, .label = u"Plain entry"_s, .prefixLabel = {}, .detail = {}, .icon = {}, .isDirectory = false, .mono = false},
			{.value = u"sub\\"_s, .label = u"sub"_s, .prefixLabel = u"dir\\"_s, .detail = u"Folder"_s, .icon = {}, .isDirectory = true, .mono = false},
			{.value = u"term"_s, .label = u"Terminal"_s, .prefixLabel = {}, .detail = u"Shell"_s, .icon = u"terminal"_s, .isDirectory = false, .mono = false},
		});
		QQmlComponent popupComp(&engine, QUrl(u"qrc:/qt/qml/RefGui/CompletionPopup.qml"_s));
		QVERIFY2(popupComp.isReady(), qPrintable(popupComp.errorString()));
		std::unique_ptr<QObject> popupObj(popupComp.createWithInitialProperties({
			{u"parent"_s, QVariant::fromValue(window->contentItem())},
			{u"width"_s, 360.0},
			{u"kind"_s, u"argument"_s},
			{u"itemModel"_s, QVariant::fromValue<QObject*>(&itemModel)},
		}));
		QVERIFY2(popupObj, qPrintable(popupComp.errorString()));
		auto* standalonePopup = qobject_cast<QQuickItem*>(popupObj.get());
		QVERIFY(standalonePopup);
		QTRY_VERIFY(standalonePopup->property("open").toBool() && standalonePopup->property("count").toInt() == 3);
		QCoreApplication::processEvents();
		itemModel.setEntries({});
		QTRY_COMPARE(standalonePopup->property("count").toInt(), 0);
		QCoreApplication::processEvents();
	}

	QVERIFY2(warningSpy.isEmpty(), "Palette, PathField, and Composer completions emitted QML warnings");
}

void TestMainWindow::configControlsValidateStrictInputsAndPreserveJsonStrings()
{
	MainFixture f;
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QQuickWindow window;
	window.resize(900, 700);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQmlComponent component(&engine);
	component.setData(R"qml(
		import QtQuick
		import RefGui
		Column {
			width: 520
			spacing: 8
			NumberField {
				objectName: "strictRatio"
				decimals: true
				minimum: 0
				maximum: 1
				exclusiveMinimum: true
				value: 0.6
			}
			KeyValueEditor {
				objectName: "jsonKv"
				valueMode: "json"
				allowReorder: true
			}
			ColorSwatchPicker {
				objectName: "strictSwatch"
				value: "#336699"
			}
		}
	)qml", QUrl(u"qrc:/qt/qml/RefGui/StrictControls.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* root = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(root);
	root->setParentItem(window.contentItem());

	// 1) NumberField rejects non-numeric text and `0` under `exclusiveMinimum: true` without silent clamping.
	auto* ratio = root->findChild<QQuickItem*>(u"strictRatio"_s);
	QVERIFY(ratio);
	auto* ratioInput = findByTypePrefix(ratio, "QQuickTextInput");
	QVERIFY(ratioInput);
	ratioInput->setProperty("text", u"abc"_s);
	QMetaObject::invokeMethod(ratio, "parseAndEmit", Q_ARG(QVariant, false));
	QVERIFY(ratio->property("hasValidationError").toBool());
	QVERIFY(ratio->property("invalidSyntax").toBool());
	QCOMPARE(ratio->property("value").toDouble(), 0.6);

	ratioInput->setProperty("text", u"0"_s);
	QMetaObject::invokeMethod(ratio, "parseAndEmit", Q_ARG(QVariant, false));
	QVERIFY(ratio->property("hasValidationError").toBool());
	QVERIFY(ratio->property("outOfRange").toBool());
	QCOMPARE(ratio->property("value").toDouble(), 0.6);
	QMetaObject::invokeMethod(ratio, "resetState");
	QVERIFY(!ratio->property("hasValidationError").toBool());
	QCOMPARE(ratioInput->property("text").toString(), u"0.6"_s);

	// 2) KeyValueEditor in "json" mode preserves quotes on strings, flags malformed JSON, and commits pending drafts.
	auto* jsonKv = root->findChild<QQuickItem*>(u"jsonKv"_s);
	QVERIFY(jsonKv);
	const QVariantList initialEntries{
		QVariantMap{{u"key"_s, u"code"_s}, {u"value"_s, u"123"_s}, {u"json"_s, u"\"123\""_s}},
		QVariantMap{{u"key"_s, u"tier"_s}, {u"value"_s, u"high"_s}, {u"json"_s, u"\"high\""_s}},
	};
	QMetaObject::invokeMethod(jsonKv, "loadFromEntries", Q_ARG(QVariant, initialEntries));
	QVariant formattedCode;
	QMetaObject::invokeMethod(jsonKv, "formatEntryValue", Q_RETURN_ARG(QVariant, formattedCode), Q_ARG(QVariant, initialEntries.at(0)));
	QCOMPARE(formattedCode.toString(), u"\"123\""_s);

	QMetaObject::invokeMethod(jsonKv, "onRowEdited", Q_ARG(QVariant, 0), Q_ARG(QVariant, u"code"_s), Q_ARG(QVariant, u"{bad"_s));
	QVERIFY(jsonKv->property("hasValidationError").toBool());
	QVariant commitResult;
	QMetaObject::invokeMethod(jsonKv, "commitPending", Q_RETURN_ARG(QVariant, commitResult));
	QVERIFY(!commitResult.toBool());
	QMetaObject::invokeMethod(jsonKv, "resetState");
	QVERIFY(!jsonKv->property("hasValidationError").toBool());

	// Pending bottom draft commits via commitPending() and reordering works.
	QList<QQuickItem*> kvInputs;
	findItem(jsonKv, [&](QQuickItem* item) {
		if(QByteArray(item->metaObject()->className()).startsWith("QQuickTextInput"))
		{
			kvInputs.append(item);
		}
		return false;
	});
	QVERIFY(kvInputs.size() >= 6); // 2 rows * 2 inputs + 2 bottom draft inputs
	QQuickItem* draftKeyInput = kvInputs.at(kvInputs.size() - 2);
	QQuickItem* draftValInput = kvInputs.at(kvInputs.size() - 1);
	draftKeyInput->setProperty("text", u"extra"_s);
	draftValInput->setProperty("text", u"\"quoted\""_s);
	QMetaObject::invokeMethod(jsonKv, "updateDraftValidation");
	QVERIFY(jsonKv->property("hasUncommittedEdit").toBool());
	QMetaObject::invokeMethod(jsonKv, "commitPending", Q_RETURN_ARG(QVariant, commitResult));
	QVERIFY(commitResult.toBool());
	QCOMPARE(jsonKv->property("entries").toList().size(), 3);
	QMetaObject::invokeMethod(jsonKv, "moveRow", Q_ARG(QVariant, 2), Q_ARG(QVariant, -1));
	QCOMPARE(jsonKv->property("entries").toList().at(1).toMap().value(u"key"_s).toString(), u"extra"_s);

	// 3) ColorSwatchPicker keeps `value` intact when invalid `#zzzzzz` is typed into the hex input.
	auto* swatch = root->findChild<QQuickItem*>(u"strictSwatch"_s);
	QVERIFY(swatch);
	auto* hexInput = findByTypePrefix(swatch, "QQuickTextInput");
	QVERIFY(hexInput);
	hexInput->forceActiveFocus();
	hexInput->setProperty("text", u"#zzzzzz"_s);
	QMetaObject::invokeMethod(hexInput, "textEdited");
	QVERIFY(swatch->property("hasValidationError").toBool());
	QCOMPARE(swatch->property("value").toString(), u"#336699"_s);
	QMetaObject::invokeMethod(swatch, "resetState");
	QVERIFY(!swatch->property("hasValidationError").toBool());
	QCOMPARE(hexInput->property("text").toString(), u"#336699"_s);
	QVERIFY2(warningSpy.isEmpty(), "Strict config controls emitted QML warnings");
}

void TestMainWindow::configDialogSupportsOpencodeAliasesInlineRenameTopBarLockAndQuitGuard()
{
	MainFixture f;
	f.stub.setConfigRawText(u"{\n"
	                        "  \"provider\": {\n"
	                        "    \"legacy\": {\n"
	                        "      \"options\": {\n"
	                        "        \"api_key\": \"{env:LEGACY_KEY}\",\n"
	                        "        \"base_url\": \"https://legacy.example.com/v1\"\n"
	                        "      },\n"
	                        "      \"models\": {\n"
	                        "        \"vision-pro\": {\n"
	                        "          \"thinking\": true,\n"
	                        "          \"modalities\": { \"input\": [\"image\", \"pdf\"] }\n"
	                        "        }\n"
	                        "      }\n"
	                        "    }\n"
	                        "  },\n"
	                        "  \"agent\": {\n"
	                        "    \"helper\": {\n"
	                        "      \"spawn\": false,\n"
	                        "      \"disabled\": true\n"
	                        "    }\n"
	                        "  },\n"
	                        "  \"mcp\": {\n"
	                        "    \"local-srv\": {\n"
	                        "      \"command\": \"npx\",\n"
	                        "      \"args\": [\"-y\", \"mcp-server\"],\n"
	                        "      \"env\": { \"MCP_TOKEN\": \"secret\" }\n"
	                        "    }\n"
	                        "  },\n"
	                        "  \"permission\": {\n"
	                        "    \"edit\": { \"*.env\": \"deny\", \"*\": \"allow\" },\n"
	                        "    \"bash\": \"ask\"\n"
	                        "  }\n"
	                        "}\n"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	auto* themeToggle = findByTypePrefix(window->contentItem(), "ThemeToggle");
	auto* splitBtn = findItem(window->contentItem(), [](QQuickItem* item) {
		return item->property("iconName").toString() == u"split"_s;
	});
	QVERIFY(themeToggle && splitBtn);
	QVERIFY(themeToggle->isEnabled() && splitBtn->isEnabled());

	// 1) Opening ConfigDialog disables top-bar buttons while `dialogs.open` is true.
	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	QVERIFY(!themeToggle->isEnabled());
	QVERIFY(!splitBtn->isEnabled());

	// 2) Opencode schema aliases populate Providers, Agents, and MCP sections accurately.
	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"providers"_s));
	QCoreApplication::processEvents();
	auto* provSection = findByName(configDialog, u"configProvidersSection"_s);
	QVERIFY(provSection);
	QMetaObject::invokeMethod(provSection, "setProviderExpanded", Q_ARG(QVariant, u"legacy"_s), Q_ARG(QVariant, true));
	QMetaObject::invokeMethod(provSection, "setModelExpanded", Q_ARG(QVariant, u"legacy"_s), Q_ARG(QVariant, u"vision-pro"_s), Q_ARG(QVariant, true));
	QCoreApplication::processEvents();
	QCOMPARE(findByName(provSection, u"providerBaseUrl_legacy"_s)->property("text").toString(), u"https://legacy.example.com/v1"_s);
	QCOMPARE(findByName(provSection, u"providerApiKey_legacy"_s)->property("text").toString(), u"{env:LEGACY_KEY}"_s);
	QVERIFY(findByName(provSection, u"modelReasoningSwitch_legacy_vision-pro"_s)->property("checked").toBool());
	auto* attachSw = findByName(provSection, u"modelAttachmentSwitch_legacy_vision-pro"_s);
	QVERIFY(attachSw && attachSw->property("checked").toBool());
	// Toggling attachment off removes "image" from modalities.input while preserving "pdf".
	QMetaObject::invokeMethod(attachSw, "toggled", Q_ARG(bool, false));
	QCOMPARE(f.workspace->configEditor()->valueAt({u"provider"_s, u"legacy"_s, u"models"_s, u"vision-pro"_s, u"modalities"_s, u"input"_s}).toStringList(),
	         (QStringList{u"pdf"_s}));
	f.workspace->configEditor()->discard();

	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"agents"_s));
	QCoreApplication::processEvents();
	auto* agentsSection = findByName(configDialog, u"configAgentsSection"_s);
	QVERIFY(agentsSection);
	QMetaObject::invokeMethod(agentsSection, "setExpanded", Q_ARG(QVariant, u"helper"_s), Q_ARG(QVariant, true));
	QCoreApplication::processEvents();
	QVERIFY(!findByName(agentsSection, u"agentCanSpawnSwitch_helper"_s)->property("checked").toBool());
	QVERIFY(findByName(agentsSection, u"agentDisableSwitch_helper"_s)->property("checked").toBool());

	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"mcp"_s));
	QCoreApplication::processEvents();
	auto* mcpSection = findByName(configDialog, u"configMcpSection"_s);
	QVERIFY(mcpSection);
	QMetaObject::invokeMethod(mcpSection, "setExpanded", Q_ARG(QVariant, u"local-srv"_s), Q_ARG(QVariant, true));
	QCoreApplication::processEvents();
	QCOMPARE(findByName(mcpSection, u"mcpCommandEditor_local-srv"_s)->property("values").toStringList(),
	         (QStringList{u"npx"_s, u"-y"_s, u"mcp-server"_s}));
	QCOMPARE(findByName(mcpSection, u"mcpEnvEditor_local-srv"_s)->property("entries").toList().size(), 1);

	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"permissions"_s));
	QCoreApplication::processEvents();
	auto* permEditor = findByName(configDialog, u"globalPermissionEditor"_s);
	QVERIFY(permEditor);
	const QVariantList loadedRules = permEditor->property("rules").toList();
	QCOMPARE(loadedRules.size(), 3);
	QCOMPARE(loadedRules.at(0).toMap().value(u"pattern"_s).toString(), u"*.env"_s);
	QCOMPARE(loadedRules.at(1).toMap().value(u"pattern"_s).toString(), u"*"_s);
	QCOMPARE(loadedRules.at(2).toMap().value(u"tool"_s).toString(), u"bash"_s);
	// 3) Inline rename commits on triggerSave() via focusSink without pressing Enter or Rename.
	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"providers"_s));
	QCoreApplication::processEvents();
	provSection = findByName(configDialog, u"configProvidersSection"_s);
	QMetaObject::invokeMethod(provSection, "setProviderExpanded", Q_ARG(QVariant, u"legacy"_s), Q_ARG(QVariant, true));
	QCoreApplication::processEvents();
	auto* renameField = findByName(provSection, u"providerRenameField_legacy"_s);
	QVERIFY(renameField);
	auto* renameInput = qobject_cast<QQuickItem*>(renameField->property("inputItem").value<QObject*>());
	QVERIFY(renameInput);
	renameInput->forceActiveFocus();
	renameField->setProperty("text", u"renamed-prov"_s);
	QMetaObject::invokeMethod(renameField, "edited");
	QVERIFY(findByName(configDialog, u"configSaveButton"_s)->isEnabled());
	QSignalSpy saved(f.workspace->configEditor(), &workspace::ConfigEditorController::saved);
	QMetaObject::invokeMethod(configDialog, "triggerSave");
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QVERIFY(f.stub.savedConfigRawText().contains(u"\"renamed-prov\""_s));
	QVERIFY(!f.stub.savedConfigRawText().contains(u"\"legacy\""_s));
	// requestQuitWindow rejects a close during save without opening the dirty guard.
	QTRY_COMPARE(saved.size(), 1);
	QVERIFY(!f.workspace->configEditor()->isBusy() && !f.workspace->configEditor()->isDirty());

	// 4) Closing the window while ConfigDialog has unsaved changes prompts `quitWindow` confirmation.
	f.workspace->configEditor()->setStringAt({u"$name"_s}, u"Unsaved Edit"_s);
	QVERIFY(f.workspace->configEditor()->isDirty());
	QVERIFY(!window->close());
	QVERIFY(window->isVisible());
	auto* dirtyBar = findByName(configDialog, u"configDirtyConfirmBar"_s);
	QVERIFY(dirtyBar && dirtyBar->isVisible());
	QCOMPARE(configDialog->property("pendingDirtyAction").toMap().value(u"type"_s).toString(), u"quitWindow"_s);
	auto* dirtyDiscardBtn = findByName(configDialog, u"configDirtyDiscardButton"_s);
	QVERIFY(dirtyDiscardBtn);
	QMetaObject::invokeMethod(dirtyDiscardBtn, "clicked");
	QTRY_VERIFY(!window->isVisible());
	QVERIFY2(warningSpy.isEmpty(), "ConfigDialog aliases, inline rename, and quit guard emitted QML warnings");
}
void TestMainWindow::tableBlockRendersAndSelectionLeavesAboveRowsUntouched()
{
	MainFixture f;
	f.stub.setMessages(u"ses_b"_s, QJsonArray{
		QJsonObject{{u"id"_s, u"u1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1}, {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Show table"_s}, {u"time"_s, 1}}}}},
		QJsonObject{{u"id"_s, u"a1"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2}, {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"| Col A | Col B |\n| :--- | ---: |\n| Alpha | 100 |\n| Bravo | 200 |\n| Charlie | 300 |"_s}, {u"time"_s, 2}}}}},
	});
	f.workspace->openSession(u"ses_b"_s);
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	QQuickItem* tableBlock = nullptr;
	QTRY_VERIFY([&] {
		tableBlock = findByTypePrefix(window->contentItem(), "TableBlock_QMLTYPE");
		return tableBlock != nullptr && tableBlock->height() > 60;
	}());
	QList<QQuickItem*> cells;
	findItem(tableBlock, [&](QQuickItem* item) {
		if(QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE"))
		{
			cells.append(item);
		}
		return false;
	});
	QCOMPARE(cells.size(), 8); // 2 header cells + 3x2 body cells
	QQuickItem* row0Cell = cells.at(2);
	QQuickItem* row1Cell = cells.at(4);
	QQuickItem* row2Cell = cells.at(6);
	auto* row2Doc = row2Cell->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(row2Doc && row2Doc->textDocument());
	QCOMPARE(row2Doc->textDocument()->toPlainText().trimmed(), u"Charlie"_s);
	const auto sceneRectOf = [](QQuickItem* item) {
		const QPointF tl = item->mapToScene(QPointF(0, 0));
		return QRect(qRound(tl.x()), qRound(tl.y()), qRound(item->width()), qRound(item->height()));
	};
	const QRect row0Rect = sceneRectOf(row0Cell);
	const QRect row1Rect = sceneRectOf(row1Cell);
	const QImage before = window->grabWindow();
	const QPoint start = row2Cell->mapToScene(QPointF(2, row2Cell->height() / 2.0)).toPoint();
	const QPoint end = row2Cell->mapToScene(QPointF(row2Cell->width() - 2, row2Cell->height() / 2.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, start);
	QTest::mouseMove(window, end);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, end);
	QTRY_VERIFY(!row2Cell->property("selectedText").toString().isEmpty());
	const QImage after = window->grabWindow();
	QCOMPARE(after.copy(row0Rect), before.copy(row0Rect));
	QCOMPARE(after.copy(row1Rect), before.copy(row1Rect));
	QVERIFY2(warningSpy.isEmpty(), "TableBlock emitted QML warnings");
}
void TestMainWindow::shimmerTextModelsHoverCtrlTAtomicImageAndCompletionsWork()
{
	MainFixture f;
	f.stub.setModels(QJsonArray{
		QJsonObject{{u"provider"_s, u"p"_s}, {u"provider_name"_s, u"Provider"_s}, {u"id"_s, u"m1"_s}, {u"name"_s, u"Model One"_s}, {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}},
		QJsonObject{{u"provider"_s, u"p"_s}, {u"provider_name"_s, u"Provider"_s}, {u"id"_s, u"m2"_s}, {u"name"_s, u"Model Two"_s}, {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}},
	});
	// Update ses_a to have a configured model with variants.
	QJsonObject sesA = sessionInfoJson(u"ses_a"_s, {.title = u"Session ses_a"_s, .model = QJsonObject{{u"provider"_s, u"p"_s}, {u"model"_s, u"m1"_s}, {u"variant"_s, u"low"_s}}, .createdAt = 1});
	f.fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, QJsonArray{sesA, sessionInfoJson(u"ses_b"_s, {.title = u"Session ses_b"_s, .createdAt = 2})}}});
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, sesA}}}});
	f.workspace->reloadConfig();
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	// 1) ShimmerText Canvas paints bright highlight sweep pixels without warnings.
	{
		QQmlComponent shimmerComp(&engine, QUrl(u"qrc:/qt/qml/RefGui/ShimmerText.qml"_s));
		QVERIFY2(shimmerComp.isReady(), qPrintable(shimmerComp.errorString()));
		QQuickWindow shimmerWin;
		shimmerWin.resize(160, 48);
		shimmerWin.setColor(QColor(u"#16171a"_s));
		shimmerWin.show();
		QVERIFY(QTest::qWaitForWindowExposed(&shimmerWin));
		std::unique_ptr<QObject> shimmerObj(shimmerComp.createWithInitialProperties({
			{u"parent"_s, QVariant::fromValue(shimmerWin.contentItem())},
			{u"x"_s, 10},
			{u"y"_s, 10},
			{u"label"_s, u"Working"_s},
			{u"color"_s, QColor(u"#505050"_s)},
			{u"highlight"_s, QColor(u"#ffffff"_s)},
			{u"running"_s, true},
			{u"phase"_s, 0.5},
		}));
		QVERIFY2(shimmerObj, qPrintable(shimmerComp.errorString()));
		auto* shimmerItem = qobject_cast<QQuickItem*>(shimmerObj.get());
		QVERIFY(shimmerItem && shimmerItem->width() > 0);
		QCoreApplication::processEvents();
		QTest::qWait(50);
		const QImage shot = shimmerWin.grabWindow();
		int brightPixels = 0;
		for(int y = 0; y < shot.height(); ++y)
		{
			for(int x = 0; x < shot.width(); ++x)
			{
				const QColor c = shot.pixelColor(x, y);
				if(c.red() > 170 && c.green() > 170 && c.blue() > 170)
				{
					++brightPixels;
				}
			}
		}
		QVERIFY2(brightPixels > 0, "Expected ShimmerText Canvas to paint bright highlight pixels");
	}
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	QTRY_VERIFY(f.workspace->current()->composer()->variantAvailable());
	// 2) Ctrl+T cycles thinking variant via Workspace.setVariant(sessionId, "").
	QTest::keyClick(window, Qt::Key_T, Qt::ControlModifier);
	QTRY_COMPARE(f.stub.setVariantRequests().size(), 1);
	QVERIFY(!f.stub.setVariantRequests().first().contains(u"variant"_s) || f.stub.setVariantRequests().first().value(u"variant"_s).toString().isEmpty());
	// 3) ModelsDialog hover updates PickList currentIndex.
	f.workspace->commands()->run(u"models"_s);
	QQuickItem* pickList = nullptr;
	QTRY_VERIFY([&] {
		pickList = findByTypePrefix(window->contentItem(), "PickList_QMLTYPE");
		return pickList != nullptr && pickList->property("count").toInt() == 2;
	}());
	QList<QQuickItem*> pickRows;
	findItem(pickList, [&](QQuickItem* item) {
		if(QByteArray(item->metaObject()->className()).startsWith("PickRow_QMLTYPE"))
		{
			pickRows.append(item);
		}
		return false;
	});
	QCOMPARE(pickRows.size(), 2);
	const QPoint r0 = pickRows.at(0)->mapToScene(QPointF(pickRows.at(0)->width() / 2.0, pickRows.at(0)->height() / 2.0)).toPoint();
	const QPoint r1 = pickRows.at(1)->mapToScene(QPointF(pickRows.at(1)->width() / 2.0, pickRows.at(1)->height() / 2.0)).toPoint();
	QTest::mouseMove(window, r0);
	QTest::mouseMove(window, r1);
	QTRY_COMPARE(pickList->property("currentIndex").toInt(), 1);
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(f.workspace->dialog().isEmpty());
	// 4) Atomic [Image N] snapping + deletion and slash completion in Composer.qml.
	auto* composerItem = findByTypePrefix(window->contentItem(), "Composer");
	QVERIFY(composerItem);
	QMetaObject::invokeMethod(composerItem, "focusInput");
	QQuickItem* textArea = nullptr;
	QTRY_VERIFY([&] {
		textArea = qobject_cast<QQuickItem*>(window->activeFocusItem());
		return textArea != nullptr && textArea->hasActiveFocus();
	}());
	QImage img(4, 4, QImage::Format_RGB32);
	img.fill(Qt::red);
	QGuiApplication::clipboard()->setImage(img);
	QVERIFY(f.workspace->current()->composer()->pasteFromClipboard());
	QCOMPARE(f.workspace->current()->composer()->text(), u"[Image 1] "_s);
	QCOMPARE(textArea->property("cursorPosition").toInt(), 10);
	QTest::keyClick(window, Qt::Key_Left); // moves from 10 to 9 (end of "[Image 1]")
	QCOMPARE(textArea->property("cursorPosition").toInt(), 9);
	QTest::keyClick(window, Qt::Key_Left); // snaps across "[Image 1]" to 0!
	QCOMPARE(textArea->property("cursorPosition").toInt(), 0);
	QTest::keyClick(window, Qt::Key_Delete); // deletes "[Image 1] " atomically
	QCOMPARE(f.workspace->current()->composer()->text(), QString());
	QCOMPARE(f.workspace->current()->composer()->attachments()->rowCount(), 0);
	QVERIFY(f.workspace->current()->composer()->pasteFromClipboard());
	QCOMPARE(f.workspace->current()->composer()->text(), u"[Image 1] "_s);
	f.workspace->current()->composer()->clearDraft();
	const auto typeText = [&](const QString& text) { typeAsciiText(window, text); };
	// Standalone `/mod` Tab completes without trailing space.
	typeText(u"/mod"_s);
	QTest::keyClick(window, Qt::Key_Tab);
	QCOMPARE(f.workspace->current()->composer()->text(), u"/models"_s);
	f.workspace->current()->composer()->clearDraft();
	// Mid-text `/comp` Enter completes without submitting the prompt.
	typeText(u"check /comp"_s);
	QTest::keyClick(window, Qt::Key_Return);
	QCOMPARE(f.workspace->current()->composer()->text(), u"check /compact"_s);
	f.workspace->current()->composer()->clearDraft();
	// `@` file completion populates CompletionPopup via ComposerModel.files Q_PROPERTY.
	f.stub.setFiles({u"src/main.rs"_s, u"README.md"_s});
	typeText(u"@ma"_s);
	auto* popup = findByTypePrefix(composerItem, "CompletionPopup");
	QVERIFY(popup);
	QTRY_VERIFY(popup->property("open").toBool() && popup->property("kind").toString() == u"file"_s && popup->property("count").toInt() == 2);
	QTest::keyClick(window, Qt::Key_Tab);
	QCOMPARE(f.workspace->current()->composer()->text(), u"@src/main.rs "_s);
	QVERIFY2(warningSpy.isEmpty(), "ShimmerText, ModelsDialog hover, Ctrl+T, or Composer emitted QML warnings");
}
void TestMainWindow::splitJumpToEndResizeBlurFadeAndSidebarDragWork()
{
	MainFixture f;
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	// 1) Resizable sidebar: drag handle wider, then double-click to reset.
	auto* sidebar = findByTypePrefix(window->contentItem(), "Sidebar_QMLTYPE");
	auto* handle = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"sidebarResizeHandle"_s; });
	QVERIFY(sidebar && handle);
	QCOMPARE(qRound(sidebar->width()), 264);
	const QPoint hCenter = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, hCenter);
	QTest::mouseMove(window, hCenter + QPoint(20, 0));
	QTest::mouseMove(window, hCenter + QPoint(80, 0));
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, hCenter + QPoint(80, 0));
	QTRY_VERIFY(f.workspace->settings()->sidebarWidth() > 300);
	QTRY_COMPARE(qRound(sidebar->width()), f.workspace->settings()->sidebarWidth());
	const QPoint hNewCenter = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	QTest::mouseDClick(window, Qt::LeftButton, Qt::NoModifier, hNewCenter);
	QTRY_COMPARE(f.workspace->settings()->sidebarWidth(), 264);
	// Collapsing sidebar mid-drag disables drag/handle and animates smoothly to 0.
	const QPoint hResetCenter = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, hResetCenter);
	QTest::mouseMove(window, hResetCenter + QPoint(40, 0));
	QTRY_VERIFY(sidebar->property("resizing").toBool());
	const int draggedWidth = f.workspace->settings()->sidebarWidth();
	QCOMPARE(draggedWidth, 304);
	f.workspace->commands()->run(u"sidebar"_s);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, hResetCenter + QPoint(40, 0));
	QTRY_VERIFY(!sidebar->property("resizing").toBool() && !handle->isVisible());
	QTRY_COMPARE(qRound(sidebar->width()), 0);
	f.workspace->commands()->run(u"sidebar"_s);
	QTRY_COMPARE(qRound(sidebar->width()), draggedWidth);
	// 2) Enter split view, click jumpToEnd on unfocused tile without opening Composer.
	f.workspace->toggleSplit();
	QQuickItem* tile = nullptr;
	QTRY_VERIFY([&] {
		tile = findByTypePrefix(window->contentItem(), "Tile_QMLTYPE");
		return tile != nullptr && tile->property("arrived").toBool();
	}());
	f.workspace->focusTile({});
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	auto* chat = findByTypePrefix(tile, "ChatView_QMLTYPE");
	auto* pane = findByTypePrefix(tile, "SessionPane_QMLTYPE");
	QVERIFY(chat && pane);
	const qreal minY = chat->property("minContentY").toReal();
	chat->setProperty("following", false);
	chat->setProperty("contentY", minY);
	QQuickItem* jumpBtn = nullptr;
	QTRY_VERIFY([&] {
		jumpBtn = findItem(pane, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("CircleButton_QMLTYPE") && item->isVisible();
		});
		return jumpBtn != nullptr && jumpBtn->opacity() > 0.9;
	}());
	const QPoint jPos = jumpBtn->mapToScene(QPointF(jumpBtn->width() / 2.0, jumpBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, jPos);
	QTRY_VERIFY(chat->property("following").toBool());
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	// 3) Window resize in split mode updates layout and settles cleanly without blur/fade.
	window->setWidth(window->width() + 140);
	QTRY_VERIFY(tile->property("resizingLayout").toBool());
	QVERIFY(qFuzzyCompare(pane->property("opacity").toReal(), 1.0));
	QVERIFY(!pane->property("resizeBlurAmount").isValid());
	QTRY_VERIFY(!tile->property("resizingLayout").toBool() && qFuzzyCompare(pane->property("opacity").toReal(), 1.0));
	QVERIFY2(warningSpy.isEmpty(), "Sidebar drag, jumpToEnd, or split resize emitted QML warnings");
}

void TestMainWindow::sidebarSectionsCollapseExpandAndResizeWithoutOscillation()
{
	MainFixture f;
	const QJsonArray todos{
		QJsonObject{{u"content"_s, u"Inspect sidebar"_s}, {u"status"_s, u"completed"_s}},
		QJsonObject{{u"content"_s, u"Add collapse sections"_s}, {u"status"_s, u"in_progress"_s}},
	};
	f.stub.setTodos(u"ses_a"_s, todos);
	QJsonArray sessions;
	QJsonObject sesA = sessionInfoJson(u"ses_a"_s, {.title = u"Session ses_a"_s, .createdAt = 1});
	sesA[u"todos"_s] = todos;
	sessions.append(sesA);
	sessions.append(sessionInfoJson(u"ses_b"_s, {.title = u"Session ses_b"_s, .createdAt = 2}));
	for(int i = 0; i < 10; ++i)
	{
		const QString id = u"ses_extra_%1"_s.arg(i);
		f.stub.add(id, 3 + i);
		sessions.append(sessionInfoJson(id, {.title = u"Session "_s + id, .createdAt = 3 + i}));
	}
	f.fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, sessions}});
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, sesA}}}});
	QTRY_COMPARE(f.workspace->current()->todoTotal(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	auto* sidebar = findByTypePrefix(window->contentItem(), "Sidebar_QMLTYPE");
	auto* handle = findByName(window->contentItem(), u"sidebarResizeHandle"_s);
	QVERIFY(sidebar && handle);
	QCOMPARE(qRound(sidebar->width()), 264);

	// 1) Pixel-by-pixel drag increases width monotonically without oscillation, and double-click resets to 264.
	const QPoint hCenter = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, hCenter);
	QTest::mouseMove(window, hCenter + QPoint(10, 0));
	QTRY_COMPARE(f.workspace->settings()->sidebarWidth(), 274);
	QTest::mouseMove(window, hCenter + QPoint(20, 0));
	QTRY_COMPARE(f.workspace->settings()->sidebarWidth(), 284);
	QTest::mouseMove(window, hCenter + QPoint(21, 0));
	QTRY_COMPARE(f.workspace->settings()->sidebarWidth(), 285);
	QTest::mouseMove(window, hCenter + QPoint(80, 0));
	QTRY_COMPARE(f.workspace->settings()->sidebarWidth(), 344);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, hCenter + QPoint(80, 0));
	QTRY_COMPARE(qRound(sidebar->width()), 344);

	const QPoint hNewCenter = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	QTest::mouseDClick(window, Qt::LeftButton, Qt::NoModifier, hNewCenter);
	QTRY_COMPARE(f.workspace->settings()->sidebarWidth(), 264);
	QTRY_COMPARE(qRound(sidebar->width()), 264);

	// 2) Todo, Running, and History sections collapse/expand on header click and share height dynamically.
	auto* todoSection = findByName(sidebar, u"todoSection"_s);
	auto* todoHeader = findByName(sidebar, u"todoSectionHeader"_s);
	auto* todoFlickable = findByName(sidebar, u"todoListFlickable"_s);
	auto* runningHeader = findByName(sidebar, u"runningSectionHeader"_s);
	auto* runningList = findByName(sidebar, u"runningList"_s);
	auto* historyHeader = findByName(sidebar, u"historySectionHeader"_s);
	auto* historyBody = findByName(sidebar, u"historyBody"_s);
	QVERIFY(todoSection && todoHeader && todoFlickable && runningHeader && runningList && historyHeader && historyBody);
	QTRY_VERIFY(todoSection->isVisible());
	QTRY_VERIFY(todoFlickable->isVisible());
	QTRY_VERIFY(runningList->isVisible());
	QTRY_VERIFY(historyBody->isVisible());
	const qreal todoExpandedHeight = todoSection->height();
	const qreal runningHeightWithHistory = runningList->height();
	const qreal historyBodyInitialHeight = historyBody->height();
	QVERIFY(todoExpandedHeight > todoHeader->height());
	QVERIFY(runningHeightWithHistory > 0.0);
	QVERIFY(historyBodyInitialHeight > 0.0);

	const auto clickCenter = [&](QQuickItem* item) {
		const QPoint pt = item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint();
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pt);
	};

	// Collapse & expand Todo.
	clickCenter(todoHeader);
	QVERIFY(!f.workspace->settings()->sidebarTodoExpanded());
	QTRY_VERIFY(!todoFlickable->isVisible());
	QTRY_COMPARE(qRound(todoSection->height()), qRound(todoHeader->height()));
	QVERIFY(todoHeader->isVisible());

	clickCenter(todoHeader);
	QVERIFY(f.workspace->settings()->sidebarTodoExpanded());
	QTRY_VERIFY(todoFlickable->isVisible());
	QTRY_COMPARE(qRound(todoSection->height()), qRound(todoExpandedHeight));

	// Focus history search input, then collapse History -> clears focus and lets Running claim freed height.
	auto* searchInput = findByTypePrefix(historyBody, "QQuickTextInput");
	QVERIFY(searchInput);
	searchInput->forceActiveFocus();
	QTRY_VERIFY(searchInput->hasActiveFocus());

	clickCenter(historyHeader);
	QVERIFY(!f.workspace->settings()->sidebarHistoryExpanded());
	QVERIFY(!searchInput->hasActiveFocus());
	QTRY_VERIFY(!historyBody->isVisible());
	QVERIFY(historyHeader->isVisible());
	QTRY_VERIFY(runningList->height() > runningHeightWithHistory + 40.0);

	// Collapse Running -> Running list hides while its header remains visible.
	clickCenter(runningHeader);
	QVERIFY(!f.workspace->settings()->sidebarRunningExpanded());
	QTRY_VERIFY(!runningList->isVisible());
	QVERIFY(runningHeader->isVisible());

	// Expand History while Running is collapsed -> History claims the freed space.
	clickCenter(historyHeader);
	QVERIFY(f.workspace->settings()->sidebarHistoryExpanded());
	QTRY_VERIFY(historyBody->isVisible());
	QTRY_VERIFY(historyBody->height() > historyBodyInitialHeight + 40.0);

	// Expand Running -> restores original split between Running and History.
	clickCenter(runningHeader);
	QVERIFY(f.workspace->settings()->sidebarRunningExpanded());
	QTRY_VERIFY(runningList->isVisible());
	QTRY_VERIFY(qAbs(runningList->height() - runningHeightWithHistory) <= 1.0);

	// Keyboard focus and Return / Enter / Space toggle on SectionHeader, plus visible focus border.
	auto* runningBg = findByTypePrefix(runningHeader, "QQuickRectangle");
	QVERIFY(runningBg);
	runningHeader->forceActiveFocus();
	QTRY_VERIFY(runningHeader->hasActiveFocus());
	QTRY_VERIFY(runningBg->property("border").value<QObject*>() != nullptr);
	QCOMPARE(runningBg->property("border").value<QObject*>()->property("width").toReal(), 1.0);
	QTRY_VERIFY(runningBg->property("border").value<QObject*>()->property("color").value<QColor>().alpha() > 0);
	QTest::keyClick(window, Qt::Key_Space);
	QVERIFY(!f.workspace->settings()->sidebarRunningExpanded());
	QTest::keyClick(window, Qt::Key_Return);
	QVERIFY(f.workspace->settings()->sidebarRunningExpanded());
	QTest::keyClick(window, Qt::Key_Enter);
	QVERIFY(!f.workspace->settings()->sidebarRunningExpanded());
	QTest::keyClick(window, Qt::Key_Enter);
	QVERIFY(f.workspace->settings()->sidebarRunningExpanded());
	QTRY_VERIFY(runningList->isVisible());

	// At ~580px height, collapsed Todo must not show a dangling header that vanishes on expand.
	const int originalWindowHeight = window->height();
	f.workspace->settings()->setSidebarTodoExpanded(false);
	window->setHeight(580);
	QTRY_VERIFY(!sidebar->property("todoFits").toBool());
	QTRY_VERIFY(!todoSection->isVisible());
	QCOMPARE(qRound(todoSection->height()), 0);
	window->setHeight(originalWindowHeight);
	QTRY_VERIFY(sidebar->property("todoFits").toBool());
	QTRY_VERIFY(todoSection->isVisible());
	QTRY_COMPARE(qRound(todoSection->height()), qRound(todoHeader->height()));
	f.workspace->settings()->setSidebarTodoExpanded(true);
	QTRY_VERIFY(todoFlickable->isVisible());

	QVERIFY2(warningSpy.isEmpty(), "Sidebar collapse/expand, keyboard toggle, or drag emitted QML warnings");
}

void TestMainWindow::composerUndoRedoSyncsAttachmentsAndHistoryAvoidsCollision()
{
	MainFixture f;
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	auto* composerItem = findByTypePrefix(window->contentItem(), "Composer");
	QVERIFY(composerItem);
	QMetaObject::invokeMethod(composerItem, "focusInput");
	QQuickItem* textArea = nullptr;
	QTRY_VERIFY([&] {
		textArea = qobject_cast<QQuickItem*>(window->activeFocusItem());
		return textArea != nullptr && textArea->hasActiveFocus();
	}());
	auto* composer = f.workspace->current()->composer();
	QVERIFY(composer);

	QImage img(4, 4, QImage::Format_RGB32);
	img.fill(Qt::blue);
	QGuiApplication::clipboard()->setImage(img);
	const auto typeText = [&](const QString& text) {
		for(const QChar ch : text)
		{
			const Qt::Key k = ch.isLetter() ? static_cast<Qt::Key>(ch.toUpper().unicode()) : static_cast<Qt::Key>(ch.unicode());
			const Qt::KeyboardModifiers mods = ch.isUpper() ? Qt::ShiftModifier : Qt::NoModifier;
			QTest::keyClick(window, k, mods);
		}
	};
	const auto triggerRedo = [&] {
		QTest::keyClick(window, Qt::Key_Y, Qt::ControlModifier);
	};

	// 1) Attach -> type word -> Ctrl+Z restores "[Image 1] " with attachment -> Ctrl+Z restores "" -> Redo restores.
	QVERIFY(composer->pasteFromClipboard());
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	typeText(u"word"_s);
	QCOMPARE(composer->text(), u"[Image 1] word"_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] word"_s);

	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);

	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), QString());
	QCOMPARE(textArea->property("text").toString(), QString());
	QCOMPARE(composer->attachments()->rowCount(), 0);
	QVERIFY(composer->pasteFromClipboard());
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), QString());
	QCOMPARE(composer->attachments()->rowCount(), 0);

	// Re-run attach -> type -> Ctrl+Z -> Ctrl+Z -> Ctrl+Y redo path.
	QVERIFY(composer->pasteFromClipboard());
	typeText(u"word"_s);
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), QString());
	QCOMPARE(composer->attachments()->rowCount(), 0);
	triggerRedo();
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	triggerRedo();
	QCOMPARE(composer->text(), u"[Image 1] word"_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] word"_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), u"[Image 1] "_s);

	// 2) Select-all + Delete / Cut -> Ctrl+Z restores both "[Image 1] " text and attachment (next attach is [Image 2]).
	QTest::keyClick(window, Qt::Key_A, Qt::ControlModifier);
	QTest::keyClick(window, Qt::Key_Delete);
	QCOMPARE(composer->text(), QString());
	QCOMPARE(composer->attachments()->rowCount(), 0);
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);

	QTest::keyClick(window, Qt::Key_A, Qt::ControlModifier);
	QTest::keyClick(window, Qt::Key_X, Qt::ControlModifier);
	QCOMPARE(composer->text(), QString());
	QCOMPARE(composer->attachments()->rowCount(), 0);
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	QTest::keyClick(window, Qt::Key_End);
	QGuiApplication::clipboard()->setImage(img);
	QVERIFY(composer->pasteFromClipboard());
	QCOMPARE(composer->text(), u"[Image 1] [Image 2] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 2);
	QCOMPARE(composer->attachments()->index(0, 0).data(composer::AttachmentModel::TokenRole).toString(), u"[Image 1]"_s);
	QCOMPARE(composer->attachments()->index(1, 0).data(composer::AttachmentModel::TokenRole).toString(), u"[Image 2]"_s);

	// Also verify Ctrl+Shift+Z triggers Redo.
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier | Qt::ShiftModifier);
	QCOMPARE(composer->text(), u"[Image 1] [Image 2] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 2);

	// 3) Submit -> history Up recall of "[Image 1] explain" -> paste yields [Image 2] without collision.
	composer->clearDraft();
	composer->edit(u"[Image 1] explain"_s, 17);
	QVERIFY(composer->submit());
	QCOMPARE(composer->text(), QString());
	QTest::keyClick(window, Qt::Key_Up);
	QCOMPARE(composer->text(), u"[Image 1] explain"_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] explain"_s);
	QVERIFY(composer->pasteFromClipboard());
	QCOMPARE(composer->text(), u"[Image 1] explain [Image 2] "_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] explain [Image 2] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	QCOMPARE(composer->attachments()->index(0, 0).data(composer::AttachmentModel::TokenRole).toString(), u"[Image 2]"_s);

	// 4) QTextDocument built-in undo/redo is disabled, and right-click ContextMenu syncs Undo/Redo/Paste + shellMode.
	composer->clearDraft();
	QVERIFY(!textArea->property("canUndo").toBool());
	QVERIFY(!textArea->property("canRedo").toBool());
	QGuiApplication::clipboard()->setImage(img);
	QVERIFY(composer->pasteFromClipboard());
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QTest::keyClick(window, Qt::Key_A, Qt::ControlModifier);
	QTest::keyClick(window, Qt::Key_Delete);
	QCOMPARE(composer->text(), QString());
	QCOMPARE(composer->attachments()->rowCount(), 0);
	QVERIFY(!textArea->property("canUndo").toBool());
	QMetaObject::invokeMethod(textArea, "undo");
	QCOMPARE(textArea->property("text").toString(), QString());
	QCOMPARE(composer->text(), QString());

	auto* contextMenu = textArea->findChild<QObject*>(u"composerContextMenu"_s);
	auto* menuUndo = textArea->findChild<QObject*>(u"composerMenuUndo"_s);
	auto* menuRedo = textArea->findChild<QObject*>(u"composerMenuRedo"_s);
	auto* menuPaste = textArea->findChild<QObject*>(u"composerMenuPaste"_s);
	QVERIFY(contextMenu && menuUndo && menuRedo && menuPaste);
	QGuiApplication::clipboard()->setImage(img);
	QMetaObject::invokeMethod(contextMenu, "open");
	QTRY_VERIFY(contextMenu->property("visible").toBool());
	QVERIFY(menuUndo->property("enabled").toBool());
	QVERIFY(!menuRedo->property("enabled").toBool());
	QVERIFY(menuPaste->property("enabled").toBool());
	QMetaObject::invokeMethod(menuUndo, "triggered");
	QMetaObject::invokeMethod(contextMenu, "close");
	QTRY_VERIFY(!contextMenu->property("visible").toBool());
	QTRY_VERIFY(textArea->hasActiveFocus());
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(textArea->property("text").toString(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	QVERIFY(menuRedo->property("enabled").toBool());
	QMetaObject::invokeMethod(menuRedo, "triggered");
	QCOMPARE(composer->text(), QString());
	QCOMPARE(composer->attachments()->rowCount(), 0);
	QMetaObject::invokeMethod(menuUndo, "triggered");
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	QVERIFY(textArea->hasActiveFocus());
	QTest::keyClick(window, Qt::Key_End);
	QMetaObject::invokeMethod(menuPaste, "triggered");
	QCOMPARE(composer->text(), u"[Image 1] [Image 2] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 2);

	// 5) ShellMode + attachment undo/redo round-trip end-to-end in Composer.qml.
	composer->clearDraft();
	QVERIFY(textArea->hasActiveFocus());
	typeText(u"!make"_s);
	QVERIFY(composer->shellMode());
	QVERIFY(composer->submit());
	QVERIFY(!composer->shellMode());
	QVERIFY(composer->pasteFromClipboard());
	QCOMPARE(composer->attachments()->rowCount(), 1);
	QVERIFY(textArea->hasActiveFocus());
	QTest::keyClick(window, Qt::Key_Home);
	QTest::keyClick(window, Qt::Key_Up);
	QVERIFY(composer->shellMode());
	QCOMPARE(composer->text(), u"make"_s);
	QCOMPARE(composer->attachments()->rowCount(), 0);
	QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
	QVERIFY(!composer->shellMode());
	QCOMPARE(composer->text(), u"[Image 1] "_s);
	QCOMPARE(composer->attachments()->rowCount(), 1);
	QTest::keyClick(window, Qt::Key_Y, Qt::ControlModifier);
	QVERIFY(composer->shellMode());
	QCOMPARE(composer->text(), u"make"_s);
	QCOMPARE(composer->attachments()->rowCount(), 0);
	QVERIFY2(warningSpy.isEmpty(), "Composer undo/redo and token collision test emitted QML warnings");
}

void TestMainWindow::composerContextMenuBlocksClicksOnTheControlsBeneathIt()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* composerItem = findByTypePrefix(window->contentItem(), "Composer");
	QVERIFY(composerItem);
	QMetaObject::invokeMethod(composerItem, "focusInput");
	QQuickItem* textArea = nullptr;
	QTRY_VERIFY([&] {
		textArea = qobject_cast<QQuickItem*>(window->activeFocusItem());
		return textArea != nullptr && textArea->hasActiveFocus();
	}());
	auto* composer = f.workspace->current()->composer();
	QVERIFY(composer);
	composer->edit(u"hello"_s, 5);

	QObject* contextMenu = textArea->findChild<QObject*>(u"composerContextMenu"_s);
	QQuickItem* sendButton = findByTypePrefix(composerItem, "SendButton");
	QVERIFY(contextMenu && sendButton);
	QTRY_VERIFY(sendButton->property("canSend").toBool());
	const auto menuOpen = [&] {
		return contextMenu->property("opened").toBool();
	};
	const auto clickCenter = [&](QQuickItem* item) {
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint());
	};

	// Opened at the input's top-left, the menu covers the bottom-left of the composer; the send button at the
	// bottom-right lies outside it. A click there dismisses the menu and must not send.
	QMetaObject::invokeMethod(contextMenu, "open");
	QTRY_VERIFY(menuOpen());
	clickCenter(sendButton);
	QTRY_VERIFY(!menuOpen());
	QCOMPARE(composer->text(), u"hello"_s);

	// The same click with no menu open sends.
	clickCenter(sendButton);
	QTRY_COMPARE(composer->text(), QString());
	QVERIFY2(warningSpy.isEmpty(), "Composer context menu and send button test emitted QML warnings");
}

void TestMainWindow::switchClicksWithHitPaddingInsideConfigFlickableAndResetButtonsClearFields()
{
	MainFixture f;
	f.stub.setConfigRawText(u"{\n"
	                        "  \"enabled_providers\": [\"anthropic\"],\n"
	                        "  \"delay\": { \"bash\": 2 },\n"
	                        "  \"agent\": { \"build\": { \"delay\": { \"bash\": 1 } } },\n"
	                        "  \"provider\": {\n"
	                        "    \"p1\": {\n"
	                        "      \"options\": {\n"
	                        "        \"chunkTimeout\": 12000,\n"
	                        "        \"headers\": { \"X-Test\": \"1\" }\n"
	                        "      },\n"
	                        "      \"models\": {\n"
	                        "        \"m1\": {\n"
	                        "          \"limit\": { \"context\": 64000 }\n"
	                        "        }\n"
	                        "      }\n"
	                        "    }\n"
	                        "  }\n"
	                        "}\n"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	const auto findFormRowReset = [](QQuickItem* control) -> QQuickItem* {
		QQuickItem* slot = control ? control->parentItem() : nullptr;
		QQuickItem* formRow = slot ? slot->parentItem() : nullptr;
		if(!formRow)
		{
			return nullptr;
		}
		for(QQuickItem* ch : formRow->childItems())
		{
			if(QByteArray(ch->metaObject()->className()).startsWith("TextButton_QMLTYPE"))
			{
				return ch;
			}
		}
		return nullptr;
	};
	const auto scrollIntoView = [window](QQuickItem* scroller, QQuickItem* target) {
		QQuickItem* contentItem = scroller->property("contentItem").value<QQuickItem*>();
		QVERIFY(contentItem);
		QTRY_VERIFY(scroller->property("contentHeight").toReal() + 1.0
		            >= target->mapToItem(contentItem, QPointF(0.0, 0.0)).y() + target->height());
		const QPointF inContent = target->mapToItem(contentItem, QPointF(0.0, 0.0));
		const qreal viewH = scroller->height();
		const qreal maxY = std::max(0.0, scroller->property("contentHeight").toReal() - viewH);
		scroller->setProperty("contentY", std::clamp(inContent.y() - viewH / 2.0 + target->height() / 2.0, 0.0, maxY));
		QCoreApplication::processEvents();
		const QPointF targetCenter = target->mapToScene(QPointF(target->width() / 2.0, target->height() / 2.0));
		const qreal scrollerTop = scroller->mapToScene(QPointF(0.0, 0.0)).y();
		const qreal scrollerBottom = scrollerTop + viewH;
		QVERIFY(targetCenter.y() > scrollerTop && targetCenter.y() < scrollerBottom);
		QVERIFY(targetCenter.y() >= 0.0 && targetCenter.y() < window->height());
	};

	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	QQuickItem* panel = findByName(configDialog, u"configDialogPanel"_s);
	QVERIFY(panel);
	QTRY_VERIFY(panel->property("shown").toBool() && qFuzzyCompare(panel->scale(), 1.0));
	QQuickItem* scroller = findByTypePrefix(configDialog, "QQuickFlickable");
	QVERIFY(scroller);
	const auto waitFormRow = [scroller](QQuickItem* control) {
		QQuickItem* contentItem = scroller->property("contentItem").value<QQuickItem*>();
		QVERIFY(contentItem);
		QQuickItem* slot = control ? control->parentItem() : nullptr;
		QQuickItem* formRow = slot ? slot->parentItem() : nullptr;
		QVERIFY(formRow);
		QTRY_VERIFY(formRow->isVisible() && formRow->y() > 0.0
		            && scroller->property("contentHeight").toReal()
		                   >= formRow->mapToItem(contentItem, QPointF(0.0, 0.0)).y() + formRow->height());
	};

	// 1) Switch inside ConfigDialog Flickable responds to normal click and slight-drift click in hitArea padding.
	auto* autoSwitch = findByName(configDialog, u"compactionAutoSwitch"_s);
	QVERIFY(autoSwitch);
	scrollIntoView(scroller, autoSwitch);
	QVERIFY(autoSwitch->property("checked").toBool());
	const QPoint swCenter = autoSwitch->mapToScene(QPointF(autoSwitch->width() / 2.0, autoSwitch->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, swCenter);
	QTRY_VERIFY(!autoSwitch->property("checked").toBool());

	// Click inside top hit padding (y = -4) with a 2px pointer drift inside Flickable.
	const QPoint swPad = autoSwitch->mapToScene(QPointF(autoSwitch->width() / 2.0, -4.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, swPad);
	QTest::mouseMove(window, swPad + QPoint(2, 2));
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, swPad + QPoint(2, 2));
	QTRY_VERIFY(autoSwitch->property("checked").toBool());

	// 2) Reset buttons clear displayed values/entries and reset state cleanly.
	auto* enabledProvEditor = findByName(configDialog, u"enabledProvidersEditor"_s);
	QVERIFY(enabledProvEditor);
	QCOMPARE(enabledProvEditor->property("values").toStringList(), (QStringList{u"anthropic"_s}));
	QQuickItem* enabledProvReset = findFormRowReset(enabledProvEditor);
	QVERIFY(enabledProvReset);
	scrollIntoView(scroller, enabledProvReset);
	QTRY_VERIFY(enabledProvReset->isVisible());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  enabledProvReset->mapToScene(QPointF(enabledProvReset->width() / 2.0, enabledProvReset->height() / 2.0)).toPoint());
	QTRY_VERIFY(enabledProvEditor->property("values").toStringList().isEmpty());
	QTRY_VERIFY(!enabledProvReset->isVisible());
	QVERIFY(!f.workspace->configEditor()->contains({u"enabled_providers"_s}));

	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"providers"_s));
	QCoreApplication::processEvents();
	auto* provSection = findByName(configDialog, u"configProvidersSection"_s);
	QVERIFY(provSection);
	QMetaObject::invokeMethod(provSection, "setProviderExpanded", Q_ARG(QVariant, u"p1"_s), Q_ARG(QVariant, true));
	QMetaObject::invokeMethod(provSection, "setModelExpanded", Q_ARG(QVariant, u"p1"_s), Q_ARG(QVariant, u"m1"_s), Q_ARG(QVariant, true));
	QCoreApplication::processEvents();

	auto* ctxField = findByName(provSection, u"modelContextField_p1_m1"_s);
	auto* chunkField = findByName(provSection, u"providerChunkTimeout_p1"_s);
	auto* headersEd = findByName(provSection, u"providerHeadersEditor_p1"_s);
	QVERIFY(ctxField && chunkField && headersEd);
	waitFormRow(ctxField);
	QCOMPARE(ctxField->property("value").toInt(), 64000);
	QCOMPARE(chunkField->property("value").toInt(), 12000);
	QCOMPARE(headersEd->property("entries").toList().size(), 1);

	QQuickItem* ctxReset = findFormRowReset(ctxField);
	QVERIFY(ctxReset);
	scrollIntoView(scroller, ctxReset);
	QTRY_VERIFY(ctxReset->isVisible());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  ctxReset->mapToScene(QPointF(ctxReset->width() / 2.0, ctxReset->height() / 2.0)).toPoint());
	QTRY_VERIFY(!ctxField->property("hasValue").toBool());
	QCOMPARE(ctxField->property("inputText").toString(), QString());
	QTRY_VERIFY(!ctxReset->isVisible());

	QQuickItem* chunkReset = findFormRowReset(chunkField);
	QVERIFY(chunkReset);
	scrollIntoView(scroller, chunkReset);
	QTRY_VERIFY(chunkReset->isVisible());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  chunkReset->mapToScene(QPointF(chunkReset->width() / 2.0, chunkReset->height() / 2.0)).toPoint());
	QTRY_VERIFY(!chunkField->property("hasValue").toBool());
	QCOMPARE(chunkField->property("inputText").toString(), QString());
	QTRY_VERIFY(!chunkReset->isVisible());

	QQuickItem* headersReset = findFormRowReset(headersEd);
	QVERIFY(headersReset);
	scrollIntoView(scroller, headersReset);
	QTRY_VERIFY(headersReset->isVisible());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  headersReset->mapToScene(QPointF(headersReset->width() / 2.0, headersReset->height() / 2.0)).toPoint());
	QTRY_VERIFY(headersEd->property("entries").toList().isEmpty());
	QTRY_VERIFY(!headersReset->isVisible());

	auto* proxySelect = findByName(provSection, u"providerProxyMode_p1"_s);
	auto* proxyUrlField = findByName(provSection, u"providerProxyUrl_p1"_s);
	auto* extraOpts = findByName(provSection, u"extraProviderOptionsEditor_p1"_s);
	QVERIFY(proxySelect && proxyUrlField && extraOpts);
	QCOMPARE(proxySelect->property("value").toString(), u"inherit"_s);
	QVERIFY(!proxyUrlField->isVisible());
	QMetaObject::invokeMethod(proxySelect, "chooseOption", Q_ARG(QVariant, u"system"_s));
	QCOMPARE(f.workspace->configEditor()->valueAt({u"provider"_s, u"p1"_s, u"options"_s, u"proxy"_s}).toString(), u"system"_s);
	QVERIFY(!proxyUrlField->isVisible());
	QMetaObject::invokeMethod(proxySelect, "chooseOption", Q_ARG(QVariant, u"inherit"_s));
	QVERIFY(!f.workspace->configEditor()->contains({u"provider"_s, u"p1"_s, u"options"_s, u"proxy"_s}));
	QMetaObject::invokeMethod(proxySelect, "chooseOption", Q_ARG(QVariant, u"none"_s));
	QCOMPARE(f.workspace->configEditor()->valueAt({u"provider"_s, u"p1"_s, u"options"_s, u"proxy"_s}).toString(), u"none"_s);
	QVERIFY(!proxyUrlField->isVisible());
	QMetaObject::invokeMethod(proxySelect, "chooseOption", Q_ARG(QVariant, u"custom"_s));
	QTRY_VERIFY(proxyUrlField->isVisible());
	proxyUrlField->setProperty("text", u"socks5h://127.0.0.1:1080"_s);
	QMetaObject::invokeMethod(proxyUrlField, "edited");
	QCOMPARE(f.workspace->configEditor()->valueAt({u"provider"_s, u"p1"_s, u"options"_s, u"proxy"_s}).toString(), u"socks5h://127.0.0.1:1080"_s);
	QVERIFY(extraOpts->property("entries").toList().isEmpty());
	QQuickItem* proxyReset = findFormRowReset(proxySelect);
	QVERIFY(proxyReset);
	scrollIntoView(scroller, proxyReset);
	QTRY_VERIFY(proxyReset->isVisible());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  proxyReset->mapToScene(QPointF(proxyReset->width() / 2.0, proxyReset->height() / 2.0)).toPoint());
	QTRY_COMPARE(proxySelect->property("value").toString(), u"inherit"_s);
	QTRY_VERIFY(!proxyUrlField->isVisible());
	QCOMPARE(proxyUrlField->property("text").toString(), QString());
	QVERIFY(!f.workspace->configEditor()->contains({u"provider"_s, u"p1"_s, u"options"_s, u"proxy"_s}));
	QTRY_VERIFY(!proxyReset->isVisible());

	// 3) Clearing a 1-entry delay map key without blurring then clicking Reset resets delayMode cleanly,
	//    and switching delay modes clears stale invalid syntax on inactive sub-editors.
	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"permissions"_s));
	QCoreApplication::processEvents();
	auto* permSection = findByName(configDialog, u"configPermissionsSection"_s);
	QVERIFY(permSection);
	auto* delayMap = findByName(permSection, u"globalDelayMapEditor"_s);
	auto* globalDelayField = findByName(permSection, u"globalDelayField"_s);
	QVERIFY(delayMap && globalDelayField);
	QCOMPARE(permSection->property("delayMode").toString(), u"map"_s);
	QCOMPARE(delayMap->property("entries").toList().size(), 1);

	QQuickItem* delayRowKeyInput = findItem(delayMap, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickTextInput")
		       && item->property("text").toString() == u"bash"_s;
	});
	QVERIFY(delayRowKeyInput);
	scrollIntoView(scroller, delayRowKeyInput);
	delayRowKeyInput->forceActiveFocus();
	QTRY_VERIFY(delayRowKeyInput->hasActiveFocus());
	delayRowKeyInput->setProperty("text", QString());
	QMetaObject::invokeMethod(delayRowKeyInput, "textEdited");
	QCoreApplication::processEvents();

	QQuickItem* delayReset = findFormRowReset(delayMap->parentItem());
	QVERIFY(delayReset);
	scrollIntoView(scroller, delayReset);
	QTRY_VERIFY(delayReset->isVisible());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  delayReset->mapToScene(QPointF(delayReset->width() / 2.0, delayReset->height() / 2.0)).toPoint());
	QTRY_COMPARE(permSection->property("delayMode").toString(), u"none"_s);
	QVERIFY(!f.workspace->configEditor()->contains({u"delay"_s}));
	QVERIFY(delayMap->property("entries").toList().isEmpty());
	QTRY_VERIFY(!delayReset->isVisible());

	QQuickItem* delaySegmented = findByTypePrefix(delayMap->parentItem(), "Segmented_QMLTYPE");
	QVERIFY(delaySegmented);
	scrollIntoView(scroller, delaySegmented);
	const auto clickSegment = [&](QQuickItem* segmented, double fractionX) {
		const QPoint pt = segmented->mapToScene(QPointF(segmented->width() * fractionX, segmented->height() / 2.0)).toPoint();
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pt);
	};
	clickSegment(delaySegmented, 0.5); // "All tools" ("number")
	QTRY_COMPARE(permSection->property("delayMode").toString(), u"number"_s);

	QQuickItem* globalDelayInput = findByTypePrefix(globalDelayField, "QQuickTextInput");
	QVERIFY(globalDelayInput);
	waitFormRow(globalDelayField);
	scrollIntoView(scroller, globalDelayField);
	globalDelayInput->forceActiveFocus();
	QTRY_VERIFY(globalDelayInput->hasActiveFocus());
	globalDelayInput->setProperty("text", u"2abc"_s);
	QMetaObject::invokeMethod(globalDelayInput, "textEdited");
	QTRY_VERIFY(globalDelayField->property("hasValidationError").toBool());
	QVERIFY(permSection->property("hasValidationError").toBool());

	clickSegment(delaySegmented, 1.0 / 6.0); // "No delay" ("none")
	QTRY_COMPARE(permSection->property("delayMode").toString(), u"none"_s);
	QVERIFY(!globalDelayField->property("hasValidationError").toBool());
	QVERIFY(!permSection->property("hasValidationError").toBool());

	clickSegment(delaySegmented, 0.5); // back to "All tools" ("number")
	QTRY_COMPARE(permSection->property("delayMode").toString(), u"number"_s);
	QVERIFY(!globalDelayField->property("hasValidationError").toBool());
	QVERIFY(!permSection->property("hasValidationError").toBool());
	QCOMPARE(globalDelayField->property("inputText").toString(), u"2"_s);

	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"agents"_s));
	QCoreApplication::processEvents();
	auto* agentsSection = findByName(configDialog, u"configAgentsSection"_s);
	QVERIFY(agentsSection);
	QMetaObject::invokeMethod(agentsSection, "setExpanded", Q_ARG(QVariant, u"builtin:build"_s), Q_ARG(QVariant, true));
	QCoreApplication::processEvents();
	auto* agentDelayMap = findByName(agentsSection, u"agentDelayMap_build"_s);
	QVERIFY(agentDelayMap);
	waitFormRow(agentDelayMap->parentItem());
	QCOMPARE(agentDelayMap->property("entries").toList().size(), 1);
	QQuickItem* agentDelayKeyInput = findItem(agentDelayMap, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickTextInput")
		       && item->property("text").toString() == u"bash"_s;
	});
	QVERIFY(agentDelayKeyInput);
	scrollIntoView(scroller, agentDelayKeyInput);
	agentDelayKeyInput->forceActiveFocus();
	QTRY_VERIFY(agentDelayKeyInput->hasActiveFocus());
	agentDelayKeyInput->setProperty("text", QString());
	QMetaObject::invokeMethod(agentDelayKeyInput, "textEdited");
	QCoreApplication::processEvents();
	QQuickItem* agentDelayReset = findFormRowReset(agentDelayMap->parentItem());
	QVERIFY(agentDelayReset);
	scrollIntoView(scroller, agentDelayReset);
	QTRY_VERIFY(agentDelayReset->isVisible());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  agentDelayReset->mapToScene(QPointF(agentDelayReset->width() / 2.0, agentDelayReset->height() / 2.0)).toPoint());
	QTRY_VERIFY(agentDelayMap->property("entries").toList().isEmpty());
	QVERIFY(!f.workspace->configEditor()->contains({u"agent"_s, u"build"_s, u"delay"_s}));
	QTRY_VERIFY(!agentDelayReset->isVisible());
	QVERIFY2(warningSpy.isEmpty(), "Switch hit-padding or config reset test emitted QML warnings");
}

void TestMainWindow::sidebarRunningRowsReorderByLongPressDragAndPersistAcrossFrames()
{
	MainFixture f;
	f.stub.add(u"ses_c"_s, 3);
	f.fake.send({{u"kind"_s, u"sessions"_s},
	             {u"sessions"_s, QJsonArray{sessionInfoJson(u"ses_a"_s, {.title = u"Session ses_a"_s, .createdAt = 1}),
	                                      sessionInfoJson(u"ses_b"_s, {.title = u"Session ses_b"_s, .createdAt = 2}),
	                                      sessionInfoJson(u"ses_c"_s, {.title = u"Session ses_c"_s, .createdAt = 3})}}});
	QTRY_COMPARE(f.workspace->sessions()->count(), 3);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	auto* runningList = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"runningList"_s; });
	QVERIFY(runningList);
	const auto findRow = [&](const QString& sessionId) -> QQuickItem* {
		return findItem(runningList, [&sessionId](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("SessionRow_QMLTYPE")
			       && item->property("sessionId").toString() == sessionId;
		});
	};
	const auto sessionOrder = [&]() {
		QStringList out;
		const auto* model = f.workspace->sessions();
		for(int row = 0; row < model->rowCount(); ++row)
		{
			out.append(model->index(row).data(refgui::workspace::SessionListModel::SessionIdRole).toString());
		}
		return out;
	};
	QCOMPARE(sessionOrder(), (QStringList{u"ses_c"_s, u"ses_b"_s, u"ses_a"_s}));

	QQuickItem* rowA = nullptr;
	QQuickItem* rowB = nullptr;
	QQuickItem* rowC = nullptr;
	QTRY_VERIFY([&] {
		rowA = findRow(u"ses_a"_s);
		rowB = findRow(u"ses_b"_s);
		rowC = findRow(u"ses_c"_s);
		return rowA != nullptr && rowB != nullptr && rowC != nullptr && rowA->y() > rowC->y();
	}());

	// Short click still opens and detaches sessions.
	const QPoint bPos = rowB->mapToScene(QPointF(rowB->width() / 2.0, rowB->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, bPos);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, bPos);
	QTRY_VERIFY(f.workspace->currentId().isEmpty());

	// Long-press (~320ms) + drag moves ses_c down to the bottom of Running.
	const QPoint startPt = rowC->mapToScene(QPointF(rowC->width() / 2.0, rowC->height() / 2.0)).toPoint();
	const QPoint endPt = rowA->mapToScene(QPointF(rowA->width() / 2.0, rowA->height() / 2.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, startPt);
	QTest::qWait(320);
	QTRY_VERIFY(rowC->property("dragging").toBool());
	QTest::mouseMove(window, QPoint(startPt.x(), (startPt.y() + endPt.y()) / 2));
	QTest::mouseMove(window, endPt);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, endPt);
	QTRY_VERIFY(!rowC->property("dragging").toBool());
	QCOMPARE(sessionOrder(), (QStringList{u"ses_b"_s, u"ses_a"_s, u"ses_c"_s}));
	QCOMPARE(f.workspace->settings()->sidebarRunningOrder(), (QStringList{u"ses_b"_s, u"ses_a"_s, u"ses_c"_s}));
	QVERIFY(f.workspace->currentId().isEmpty()); // dragging did not trigger click open

	// New backend `sessions` frame preserves custom order and puts newly created ses_d at the top.
	f.stub.add(u"ses_d"_s, 4);
	f.fake.send({{u"kind"_s, u"sessions"_s},
	             {u"sessions"_s, QJsonArray{sessionInfoJson(u"ses_a"_s, {.title = u"Session ses_a"_s, .createdAt = 1}),
	                                      sessionInfoJson(u"ses_b"_s, {.title = u"Session ses_b"_s, .createdAt = 2}),
	                                      sessionInfoJson(u"ses_c"_s, {.title = u"Session ses_c"_s, .createdAt = 3}),
	                                      sessionInfoJson(u"ses_d"_s, {.title = u"Session ses_d"_s, .createdAt = 4})}}});
	QTRY_COMPARE(f.workspace->sessions()->count(), 4);
	QCOMPARE(sessionOrder(), (QStringList{u"ses_d"_s, u"ses_b"_s, u"ses_a"_s, u"ses_c"_s}));
	QVERIFY2(warningSpy.isEmpty(), "Sidebar running reorder test emitted QML warnings");
}

void TestMainWindow::uiZoomSettingsShortcutsResizeAndPopupsScaleCleanly()
{
	MainFixture f;
	QJsonArray models;
	for(int i = 0; i < 12; ++i)
	{
		models.append(QJsonObject{{u"provider"_s, u"p"_s},
		                          {u"provider_name"_s, u"Provider"_s},
		                          {u"id"_s, u"m%1"_s.arg(i)},
		                          {u"name"_s, u"Model %1"_s.arg(i)}});
	}
	f.stub.setModels(models);
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.workspace->config()->models().size(), 12);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	auto* scaledRoot = findByName(window->contentItem(), u"scaledRoot"_s);
	auto* handle = findByName(window->contentItem(), u"sidebarResizeHandle"_s);
	QVERIFY(scaledRoot && handle);
	QVERIFY(qFuzzyCompare(scaledRoot->scale(), 1.0));

	// 1) SettingsDialog zoom buttons (5% step) and editable uiScaleInput update uiScale, scaledRoot, and Icon sourceSize.
	f.workspace->commands()->run(u"settings"_s);
	QQuickItem* settingsDialog = nullptr;
	QTRY_VERIFY([&] {
		settingsDialog = findByTypePrefix(window->contentItem(), "SettingsDialog_QMLTYPE");
		return settingsDialog != nullptr && settingsDialog->isVisible();
	}());
	auto* panel = findByTypePrefix(settingsDialog, "QQuickRectangle");
	QVERIFY(panel);
	QTRY_VERIFY(qFuzzyCompare(panel->scale(), 1.0) && qFuzzyCompare(panel->property("dropOffset").toReal() + 1.0, 1.0));

	auto* outBtn = findByName(settingsDialog, u"uiScaleOutButton"_s);
	auto* inBtn = findByName(settingsDialog, u"uiScaleInButton"_s);
	auto* resetBtn = findByName(settingsDialog, u"uiScaleResetButton"_s);
	auto* scaleInput = findByName(settingsDialog, u"uiScaleInput"_s);
	QVERIFY(outBtn && inBtn && resetBtn && scaleInput);
	auto scalePercentText = [scaleInput]() {
		QString text = scaleInput->property("text").toString().trimmed();
		text.remove(u'%');
		return text;
	};
	QCOMPARE(scalePercentText(), u"100"_s);
	QVERIFY(!resetBtn->isVisible());

	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  inBtn->mapToScene(QPointF(inBtn->width() / 2.0, inBtn->height() / 2.0)).toPoint());
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.05));
	QCOMPARE(scalePercentText(), u"105"_s);
	QVERIFY(resetBtn->isVisible());
	QVERIFY(qFuzzyCompare(scaledRoot->scale(), 1.05));
	QVERIFY(qFuzzyCompare(scaledRoot->width(), window->width() / 1.05));
	QPointF prevResetCenter;
	bool hasPrevResetCenter = false;
	QTRY_VERIFY([&] {
		if(!resetBtn->isVisible() || resetBtn->width() <= 0.0 || resetBtn->height() <= 0.0)
		{
			hasPrevResetCenter = false;
			return false;
		}
		if(outBtn->x() < resetBtn->width() + 7.0)
		{
			hasPrevResetCenter = false;
			return false;
		}
		const QPointF center = resetBtn->mapToScene(QPointF(resetBtn->width() / 2.0, resetBtn->height() / 2.0));
		if(center.x() < 0.0 || center.x() >= window->width() || center.y() < 0.0 || center.y() >= window->height())
		{
			hasPrevResetCenter = false;
			return false;
		}
		const bool settled = hasPrevResetCenter && center == prevResetCenter;
		prevResetCenter = center;
		hasPrevResetCenter = true;
		return settled;
	}());

	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  resetBtn->mapToScene(QPointF(resetBtn->width() / 2.0, resetBtn->height() / 2.0)).toPoint());
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.0));
	QCOMPARE(scalePercentText(), u"100"_s);
	QVERIFY(!resetBtn->isVisible());

	scaleInput->forceActiveFocus();
	QTRY_VERIFY(scaleInput->hasActiveFocus());
	QMetaObject::invokeMethod(scaleInput, "selectAll");
	typeAsciiText(window, u"135"_s);
	QTest::keyClick(window, Qt::Key_Return);
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.35));
	QTRY_VERIFY(qFuzzyCompare(scaledRoot->scale(), 1.35));

	scaleInput->forceActiveFocus();
	QTRY_VERIFY(scaleInput->hasActiveFocus());
	QMetaObject::invokeMethod(scaleInput, "selectAll");
	typeAsciiText(window, u"250"_s);
	QTest::keyClick(window, Qt::Key_Return);
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 2.5));
	QTRY_VERIFY(qFuzzyCompare(scaledRoot->scale(), 2.5));

	auto* sidebar = findByTypePrefix(window->contentItem(), "Sidebar_QMLTYPE");
	QVERIFY(sidebar);
	auto* sidebarIcon = findByTypePrefix(sidebar, "Icon_QMLTYPE");
	QVERIFY(sidebarIcon);
	const int iconSize = sidebarIcon->property("size").toInt();
	const qreal expectedDpr = std::max<qreal>(1.0, (window->effectiveDevicePixelRatio() > 0.0 ? window->effectiveDevicePixelRatio() : 1.0) * 2.5);
	const int expectedIconPx = std::max(1, static_cast<int>(qRound(iconSize * expectedDpr)));
	QCOMPARE(sidebarIcon->implicitWidth(), static_cast<qreal>(iconSize));
	QCOMPARE(sidebarIcon->implicitHeight(), static_cast<qreal>(iconSize));
	QCOMPARE(sidebarIcon->property("sourceSize").toSize(), QSize(expectedIconPx, expectedIconPx));
	settingsDialog->forceActiveFocus();
	QTest::keyClick(window, Qt::Key_0, Qt::ControlModifier);
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.0));

	// 2) Shortcuts Ctrl+= / Ctrl+- / Ctrl+0 (5% step) work in SettingsDialog, and are suppressed in CommandPalette.
	QTest::keyClick(window, Qt::Key_Equal, Qt::ControlModifier);
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.05));
	QTest::keyClick(window, Qt::Key_Minus, Qt::ControlModifier);
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.0));
	QTest::keyClick(window, Qt::Key_Equal, Qt::ControlModifier);
	QTest::keyClick(window, Qt::Key_Equal, Qt::ControlModifier);
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.1));
	QTest::keyClick(window, Qt::Key_0, Qt::ControlModifier);
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.0));

	f.workspace->openDialog(u"palette"_s);
	QTRY_VERIFY(findByTypePrefix(window->contentItem(), "CommandPalette") != nullptr);
	QTest::keyClick(window, Qt::Key_Equal, Qt::ControlModifier);
	QCoreApplication::processEvents();
	QVERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.0));
	f.workspace->closeDialog();
	QTRY_VERIFY(findByTypePrefix(window->contentItem(), "CommandPalette") == nullptr);

	// 3) Zoom to 1.2 and verify Sidebar resize scales delta by 1 / UiScale.factor.
	for(int i = 0; i < 4; ++i)
	{
		QTest::keyClick(window, Qt::Key_Equal, Qt::ControlModifier);
	}
	QTRY_VERIFY(qFuzzyCompare(f.workspace->settings()->uiScale(), 1.2));
	QCOMPARE(f.workspace->settings()->sidebarWidth(), 264);
	const QPoint hCenter = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, hCenter);
	QTest::mouseMove(window, hCenter + QPoint(20, 0));
	QTRY_VERIFY(sidebar->property("resizing").toBool());
	QTest::mouseMove(window, hCenter + QPoint(60, 0));
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, hCenter + QPoint(60, 0));
	QTRY_VERIFY(std::abs(f.workspace->settings()->sidebarWidth() - 314) <= 1);

	// 4) SelectField and ContextMenu popups scale cleanly under zoom, and scrolled SelectField hover hits exact row.
	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	QQuickItem* profileSelect = findByName(configDialog, u"configProfileSelect"_s);
	QVERIFY(profileSelect);
	QTRY_VERIFY(profileSelect->property("enabled").toBool());
	QMetaObject::invokeMethod(profileSelect, "openPopup");
	QObject* selectPopup = nullptr;
	for(QObject* ch : profileSelect->children())
	{
		if(ch->objectName() == u"selectPopup"_s)
		{
			selectPopup = ch;
			break;
		}
	}
	QVERIFY(selectPopup);
	QTRY_VERIFY(selectPopup->property("opened").toBool());
	QQuickItem* selectContent = selectPopup->property("contentItem").value<QQuickItem*>();
	QVERIFY(selectContent && !selectContent->childItems().isEmpty());
	QQuickItem* selectInner = selectContent->childItems().first();
	QVERIFY(qFuzzyCompare(selectInner->scale(), 1.2));
	QVERIFY(qFuzzyCompare(selectPopup->property("width").toReal(), selectInner->width() * 1.2));
	QMetaObject::invokeMethod(selectPopup, "close");
	QTRY_VERIFY(!selectPopup->property("opened").toBool());

	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"agents"_s));
	QCoreApplication::processEvents();
	QQuickItem* agentsSection = findByName(configDialog, u"configAgentsSection"_s);
	QVERIFY(agentsSection);
	QMetaObject::invokeMethod(agentsSection, "setExpanded", Q_ARG(QVariant, u"builtin:build"_s), Q_ARG(QVariant, true));
	QCoreApplication::processEvents();
	QQuickItem* modelSelect = findItem(agentsSection, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("SelectField_QMLTYPE")
		       && item->property("placeholderText").toString() == u"Inherit top-level model"_s;
	});
	QVERIFY(modelSelect);
	QMetaObject::invokeMethod(modelSelect, "openPopup");
	QObject* modelPopup = nullptr;
	for(QObject* ch : modelSelect->children())
	{
		if(ch->objectName() == u"selectPopup"_s)
		{
			modelPopup = ch;
			break;
		}
	}
	QVERIFY(modelPopup);
	QTRY_VERIFY(modelPopup->property("opened").toBool());
	QQuickItem* modelPopupContent = modelPopup->property("contentItem").value<QQuickItem*>();
	QVERIFY(modelPopupContent);
	QQuickItem* modelListView = findByTypePrefix(modelPopupContent, "QQuickListView");
	QVERIFY(modelListView);
	QTRY_VERIFY(modelListView->property("contentHeight").toReal() > modelListView->height());
	const qreal optRowH = modelSelect->property("optionRowHeight").toReal();
	modelListView->setProperty("contentY", optRowH * 3.0);
	QCoreApplication::processEvents();
	const QPoint row4Pt = modelListView->mapToScene(QPointF(modelListView->width() / 2.0, optRowH * 1.5)).toPoint();
	const QPoint row5Pt = modelListView->mapToScene(QPointF(modelListView->width() / 2.0, optRowH * 2.5)).toPoint();
	QTest::mouseMove(window, row4Pt);
	QTest::mouseMove(window, row5Pt);
	QTRY_COMPARE(modelListView->property("currentIndex").toInt(), 5);
	QMetaObject::invokeMethod(modelPopup, "close");

	f.workspace->closeDialog();
	QTRY_VERIFY(findByName(window->contentItem(), u"configDialog"_s) == nullptr);

	auto* rowA = findItem(window->contentItem(), [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("SessionRow_QMLTYPE")
		       && item->property("sessionId").toString() == u"ses_a"_s;
	});
	QVERIFY(rowA);
	QObject* menuObj = nullptr;
	for(QObject* ch : rowA->children())
	{
		if(QByteArray(ch->metaObject()->className()).startsWith("ContextMenu_QMLTYPE"))
		{
			menuObj = ch;
			break;
		}
	}
	QVERIFY(menuObj);
	QMetaObject::invokeMethod(menuObj, "openAt", Q_ARG(QPointF, QPointF(12.0, 12.0)));
	QTRY_VERIFY(menuObj->property("opened").toBool());
	QQuickItem* menuContent = menuObj->property("contentItem").value<QQuickItem*>();
	QVERIFY(menuContent);
	QQuickItem* menuInner = findItem(menuContent, [](QQuickItem* item) { return item->objectName() == u"contextMenuInner"_s; });
	QVERIFY(menuInner);
	QVERIFY(qFuzzyCompare(menuInner->scale(), 1.2));
	QVERIFY(qFuzzyCompare(menuObj->property("width").toReal(), menuInner->width() * 1.2));
	QList<QQuickItem*> menuEntries;
	findItem(menuContent, [&menuEntries](QQuickItem* item) {
		if(item->objectName() == u"contextMenuEntry"_s)
		{
			menuEntries.append(item);
		}
		return false;
	});
	QVERIFY(menuEntries.size() >= 2);
	for(QQuickItem* entry : menuEntries)
	{
		QVERIFY(entry->width() > 0.0);
		QVERIFY(qAbs(entry->width() - menuEntries.first()->width()) < 0.5);
	}
	QMetaObject::invokeMethod(menuObj, "close");
	QTRY_VERIFY(!menuObj->property("opened").toBool());

	QQuickItem* settingsBtn = findItem(sidebar, [](QQuickItem* item) {
		return item->property("iconName").toString() == u"sliders"_s
		       && item->property("tooltipText").toString() == u"Settings"_s;
	});
	QVERIFY(settingsBtn);
	QObject* settingsTip = nullptr;
	for(QObject* ch : settingsBtn->findChildren<QObject*>())
	{
		if(QByteArray(ch->metaObject()->className()).startsWith("PlainToolTip")
		   && ch->property("text").toString() == u"Settings"_s)
		{
			settingsTip = ch;
			break;
		}
	}
	QVERIFY(settingsTip);
	settingsTip->setProperty("delay", 0);

	const auto verifyToolTipGeometry = [&](double scale) {
		f.workspace->settings()->setUiScale(scale);
		QTRY_VERIFY(qFuzzyCompare(scaledRoot->scale(), scale));
		QCoreApplication::processEvents();

		settingsTip->setProperty("visible", true);
		QTRY_VERIFY(settingsTip->property("opened").toBool());
		QQuickItem* tipContent = settingsTip->property("contentItem").value<QQuickItem*>();
		QVERIFY(tipContent && !tipContent->childItems().isEmpty());
		QQuickItem* tipInner = tipContent->childItems().first();
		QTRY_VERIFY(qFuzzyCompare(tipInner->scale(), scale));
		const qreal tipW = settingsTip->property("width").toReal();
		const qreal tipH = settingsTip->property("height").toReal();
		QVERIFY(qFuzzyCompare(tipW, tipInner->width() * scale));
		QVERIFY(qFuzzyCompare(tipH, tipInner->height() * scale));

		const QPointF tipTopLeft = tipContent->mapToScene(QPointF(0.0, 0.0));
		const QPointF btnTopLeft = settingsBtn->mapToScene(QPointF(0.0, 0.0));
		const QPointF btnBottomRight = settingsBtn->mapToScene(QPointF(settingsBtn->width(), settingsBtn->height()));
		const qreal tipCenterX = tipTopLeft.x() + tipW / 2.0;
		const qreal btnCenterX = (btnTopLeft.x() + btnBottomRight.x()) / 2.0;
		const qreal tipBottomY = tipTopLeft.y() + tipH;
		QVERIFY2(std::abs(tipCenterX - btnCenterX) <= 1.5,
		         qPrintable(u"tipCenterX=%1 btnCenterX=%2 scale=%3"_s.arg(tipCenterX).arg(btnCenterX).arg(scale)));
		QVERIFY2(tipBottomY < btnTopLeft.y(),
		         qPrintable(u"tipBottomY=%1 btnTopLeft.y=%2 scale=%3"_s.arg(tipBottomY).arg(btnTopLeft.y()).arg(scale)));
		QVERIFY2(std::abs((btnTopLeft.y() - tipBottomY) - 3.0 * scale) <= 1.5,
		         qPrintable(u"gap=%1 expected=%2 scale=%3"_s.arg(btnTopLeft.y() - tipBottomY).arg(3.0 * scale).arg(scale)));

		settingsTip->setProperty("visible", false);
		QTRY_VERIFY(!settingsTip->property("opened").toBool());
	};
	verifyToolTipGeometry(1.5);
	verifyToolTipGeometry(0.7);
	QVERIFY2(warningSpy.isEmpty(), "UI zoom test emitted QML warnings");
}

void TestMainWindow::sidebarVerticalSplittersResizePersistAndReset()
{
	MainFixture f;
	const QJsonArray todos{
		QJsonObject{{u"content"_s, u"First todo"_s}, {u"status"_s, u"completed"_s}},
		QJsonObject{{u"content"_s, u"Second todo"_s}, {u"status"_s, u"in_progress"_s}},
	};
	f.stub.setTodos(u"ses_a"_s, todos);
	QJsonArray sessions;
	QJsonObject sesA = sessionInfoJson(u"ses_a"_s, {.title = u"Session ses_a"_s, .createdAt = 1});
	sesA[u"todos"_s] = todos;
	sessions.append(sesA);
	sessions.append(sessionInfoJson(u"ses_b"_s, {.title = u"Session ses_b"_s, .createdAt = 2}));
	for(int i = 0; i < 10; ++i)
	{
		const QString id = u"ses_extra_%1"_s.arg(i);
		f.stub.add(id, 3 + i);
		sessions.append(sessionInfoJson(id, {.title = u"Session "_s + id, .createdAt = 3 + i}));
	}
	f.fake.send({{u"kind"_s, u"sessions"_s}, {u"sessions"_s, sessions}});
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, sesA}}}});
	QTRY_COMPARE(f.workspace->current()->todoTotal(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	auto* sidebar = findByTypePrefix(window->contentItem(), "Sidebar_QMLTYPE");
	auto* todoSection = findByName(sidebar, u"todoSection"_s);
	auto* runningList = findByName(sidebar, u"runningList"_s);
	auto* todoHandle = findByName(sidebar, u"todoResizeHandle"_s);
	auto* runningHandle = findByName(sidebar, u"runningResizeHandle"_s);
	QVERIFY(sidebar && todoSection && runningList && todoHandle && runningHandle);
	QTRY_VERIFY(todoHandle->isVisible() && runningHandle->isVisible());
	QTRY_VERIFY(todoSection->height() > 0.0 && qFuzzyCompare(todoSection->height(), sidebar->property("todoHeight").toReal()));
	QTRY_VERIFY(runningList->height() > 0.0 && qFuzzyCompare(runningList->height(), sidebar->property("runningTargetHeight").toReal()));

	const qreal initialTodoH = todoSection->height();
	const QPoint todoPt = todoHandle->mapToScene(QPointF(todoHandle->width() / 2.0, todoHandle->height() / 2.0)).toPoint();
	QTest::mouseMove(window, todoPt);
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, todoPt);
	QTest::mouseMove(window, todoPt + QPoint(0, 15));
	QTest::mouseMove(window, todoPt + QPoint(0, 40));
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, todoPt + QPoint(0, 40));
	QTRY_VERIFY(f.workspace->settings()->sidebarTodoHeight() > 0);
	QVERIFY2(std::abs(f.workspace->settings()->sidebarTodoHeight() - qRound(initialTodoH + 40.0)) <= 2,
	         qPrintable(u"todoHeight=%1 initial=%2"_s.arg(f.workspace->settings()->sidebarTodoHeight()).arg(initialTodoH)));
	QTRY_COMPARE(qRound(todoSection->height()), f.workspace->settings()->sidebarTodoHeight());
	QTRY_VERIFY(qFuzzyCompare(runningList->height(), sidebar->property("runningTargetHeight").toReal()));

	const qreal initialRunningH = runningList->height();
	const QPoint runPt = runningHandle->mapToScene(QPointF(runningHandle->width() / 2.0, runningHandle->height() / 2.0)).toPoint();
	QTest::mouseMove(window, runPt);
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, runPt);
	QTest::mouseMove(window, runPt + QPoint(0, -15));
	QTest::mouseMove(window, runPt + QPoint(0, -40));
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, runPt + QPoint(0, -40));
	QTRY_VERIFY(f.workspace->settings()->sidebarRunningHeight() > 0);
	QVERIFY2(std::abs(f.workspace->settings()->sidebarRunningHeight() - qRound(initialRunningH - 40.0)) <= 2,
	         qPrintable(u"runningHeight=%1 initial=%2"_s.arg(f.workspace->settings()->sidebarRunningHeight()).arg(initialRunningH)));
	QTRY_COMPARE(qRound(runningList->height()), f.workspace->settings()->sidebarRunningHeight());
	// Double-click resets each section height to 0 (auto).
	const QPoint todoNewPt = todoHandle->mapToScene(QPointF(todoHandle->width() / 2.0, todoHandle->height() / 2.0)).toPoint();
	QTest::mouseDClick(window, Qt::LeftButton, Qt::NoModifier, todoNewPt);
	QTRY_COMPARE(f.workspace->settings()->sidebarTodoHeight(), 0);

	const QPoint runNewPt = runningHandle->mapToScene(QPointF(runningHandle->width() / 2.0, runningHandle->height() / 2.0)).toPoint();
	QTest::mouseDClick(window, Qt::LeftButton, Qt::NoModifier, runNewPt);
	QTRY_COMPARE(f.workspace->settings()->sidebarRunningHeight(), 0);
	QVERIFY2(warningSpy.isEmpty(), "Sidebar vertical splitter resize emitted QML warnings");
}

void TestMainWindow::tileEnlargeKeepsResizingLayoutUntilWidthAnimationSettles()
{
	MainFixture f;
	for(int i = 0; i < 3; ++i)
	{
		f.stub.add(u"ses_extra_%1"_s.arg(i), 10 + i);
	}

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1200, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QQuickItem* tileB = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("sessionId").toString() == u"ses_b"_s && candidate->property("arrived").toBool())
			{
				tileB = candidate;
			}
		}
		return tileB != nullptr;
	}());
	QQuickItem* pane = findByTypePrefix(tileB, "SessionPane");
	QVERIFY(pane);
	QVERIFY(tileGrid->width() > pane->width() + 100.0);

	// Zooming in enters resizingLayout and keeps it active past resizeSettleMs (130ms) until widthAnim (480ms) ends.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY(tileB->property("resizingLayout").toBool());
	QTest::qWait(180);
	QVERIFY(tileB->property("resizingLayout").toBool());
	QVERIFY(qFuzzyCompare(pane->property("opacity").toReal(), 1.0));

	QTRY_VERIFY_WITH_TIMEOUT(!tileB->property("resizingLayout").toBool(), 2000);
	QVERIFY(qFuzzyCompare(tileB->property("settledLayoutWidth").toReal(), tileB->property("paneTargetWidth").toReal()));
	QTRY_VERIFY(qFuzzyCompare(pane->property("opacity").toReal(), 1.0));
	QVERIFY2(warningSpy.isEmpty(), "Tile enlarge transition emitted QML warnings");
}

void TestMainWindow::zoomedTileSwitchUsesFullWidthFromFirstFrame()
{
	MainFixture f;
	qint64 createdAt = 10;
	for(const QString& id : {u"ses_c"_s, u"ses_d"_s, u"ses_e"_s, u"ses_f"_s, u"ses_g"_s})
	{
		f.stub.add(id, ++createdAt);
		f.stub.setMessages(id, manyMessagesJson());
	}

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1200, 560);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QQuickItem* flick = findByTypePrefix(tileGrid, "QQuickFlickable");
	QVERIFY(flick);

	struct TileParts
	{
		QPointer<QQuickItem> tile;
		QPointer<QQuickItem> frame;
		QPointer<QQuickItem> header;
		QPointer<QQuickItem> pane;
		QPointer<QQuickItem> chat;
	};
	const auto inspectTile = [](QQuickItem* tile) -> TileParts {
		TileParts parts;
		parts.tile = tile;
		if(tile == nullptr)
		{
			return parts;
		}
		for(QQuickItem* child : tile->childItems())
		{
			if(QByteArray(child->metaObject()->className()).startsWith("QQuickRectangle"))
			{
				parts.frame = child;
				break;
			}
		}
		if(parts.frame)
		{
			for(QQuickItem* child : parts.frame->childItems())
			{
				if(QByteArray(child->metaObject()->className()).startsWith("QQuickRectangle"))
				{
					parts.header = child;
					break;
				}
			}
			parts.pane = findByTypePrefix(parts.frame, "SessionPane");
			parts.chat = parts.pane ? findByTypePrefix(parts.pane, "ChatView") : nullptr;
		}
		return parts;
	};
	const auto borderWidth = [](QQuickItem* frame) -> qreal {
		QObject* border = frame ? frame->property("border").value<QObject*>() : nullptr;
		return border ? border->property("width").toReal() : -1.0;
	};
	const auto isInside = [](const QQuickItem* item, const QQuickItem* ancestor) {
		for(const QQuickItem* cur = item; cur != nullptr; cur = cur->parentItem())
		{
			if(cur == ancestor)
			{
				return true;
			}
		}
		return false;
	};
	const auto findTileById = [&](const QString& sessionId) -> QQuickItem* {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("sessionId").toString() == sessionId && !candidate->property("leaving").toBool())
			{
				return candidate;
			}
		}
		return nullptr;
	};

	QQuickItem* rawA = nullptr;
	QQuickItem* rawB = nullptr;
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		rawA = findTileById(u"ses_b"_s);
		rawB = findTileById(u"ses_c"_s);
		return rawA != nullptr && rawB != nullptr
		       && rawA->property("arrived").toBool() && rawB->property("arrived").toBool()
		       && !rawA->property("resizingLayout").toBool() && !rawB->property("resizingLayout").toBool()
		       && flick->property("contentHeight").toReal() > flick->height() + 100.0;
	}(), 3000);
	const TileParts a = inspectTile(rawA);
	const TileParts b = inspectTile(rawB);
	QVERIFY(a.tile && a.frame && a.header && a.pane && a.chat);
	QVERIFY(b.tile && b.frame && b.header && b.pane && b.chat);
	QVERIFY(a.tile->width() < tileGrid->width() - 100.0);
	QVERIFY(b.tile->width() < tileGrid->width() - 100.0);
	QVERIFY(qAbs(a.tile->x() - b.tile->x()) > 10.0 || qAbs(a.tile->y() - b.tile->y()) > 10.0);

	const auto verifyDirectSwap = [&](const TileParts& outgoing, const TileParts& incoming, const QString& targetId, bool viaOpenSession) {
		QStringList failures;
		bool recording = false;
		bool sawIncomingVisible = false;
		int sampledFrames = 0;
		const auto recordSample = [&](const char* phase) {
			const qreal gridW = tileGrid->width();
			const qreal gridH = tileGrid->height();
			const bool incomingExpanded = incoming.tile->property("expanded").toBool();
			if(incoming.tile->opacity() > 0.0)
			{
				sawIncomingVisible = true;
			}
			if(incomingExpanded || incoming.tile->opacity() > 0.0)
			{
				const QPointF origin = incoming.tile->mapToItem(tileGrid, QPointF(0.0, 0.0));
				const qreal bw = borderWidth(incoming.frame);
				const qreal layoutW = incoming.pane->property("layoutWidth").toReal();
				const qreal settledW = incoming.tile->property("settledLayoutWidth").toReal();
				const qreal targetW = incoming.tile->property("paneTargetWidth").toReal();
				const bool layoutCompact = incoming.pane->property("layoutCompact").toBool();
				const bool resizing = incoming.tile->property("resizingLayout").toBool();
				if(qAbs(origin.x()) > 0.5 || qAbs(origin.y()) > 0.5
				   || qAbs(incoming.tile->width() - gridW) > 0.5 || qAbs(incoming.tile->height() - gridH) > 0.5
				   || qAbs(incoming.tile->scale() - 1.0) > 0.001 || qAbs(incoming.frame->scale() - 1.0) > 0.001
				   || incoming.header->height() > 0.5 || bw > 0.5
				   || incoming.pane->x() > 0.5 || incoming.pane->y() > 0.5
				   || qAbs(incoming.pane->width() - gridW) > 1.0 || qAbs(incoming.pane->height() - gridH) > 1.0
				   || qAbs(layoutW - gridW) > 1.0 || qAbs(settledW - gridW) > 1.0 || qAbs(targetW - gridW) > 1.0
				   || layoutCompact || resizing)
				{
					failures.append(u"[%1] incoming(%2) op=%3 origin=(%4,%5) tile=%6x%7 grid=%8x%9 scale=%10/%11 headerH=%12 border=%13 pane=(%14,%15 %16x%17) layoutW=%18 settledW=%19 targetW=%20 compact=%21 resizing=%22"_s
					                    .arg(QString::fromLatin1(phase), targetId)
					                    .arg(incoming.tile->opacity()).arg(origin.x()).arg(origin.y())
					                    .arg(incoming.tile->width()).arg(incoming.tile->height())
					                    .arg(gridW).arg(gridH)
					                    .arg(incoming.tile->scale()).arg(incoming.frame->scale())
					                    .arg(incoming.header->height()).arg(bw)
					                    .arg(incoming.pane->x()).arg(incoming.pane->y())
					                    .arg(incoming.pane->width()).arg(incoming.pane->height())
					                    .arg(layoutW).arg(settledW).arg(targetW)
					                    .arg(layoutCompact).arg(resizing));
				}
			}
			if(outgoing.tile->opacity() > 0.0)
			{
				const QPointF originOut = outgoing.tile->mapToItem(tileGrid, QPointF(0.0, 0.0));
				const bool focusInOutgoing = isInside(window->activeFocusItem(), outgoing.tile);
				if(qAbs(originOut.x()) > 0.5 || qAbs(originOut.y()) > 0.5
				   || qAbs(outgoing.tile->width() - gridW) > 0.5 || qAbs(outgoing.tile->height() - gridH) > 0.5
				   || qAbs(outgoing.tile->scale() - 1.0) > 0.001 || outgoing.header->height() > 0.5
				   || outgoing.tile->isEnabled() || outgoing.tile->z() >= incoming.tile->z() || focusInOutgoing)
				{
					failures.append(u"[%1] outgoing op=%2 origin=(%3,%4) tile=%5x%6 grid=%7x%8 scale=%9 headerH=%10 enabled=%11 z=%12/%13 focusInOut=%14"_s
					                    .arg(QString::fromLatin1(phase))
					                    .arg(outgoing.tile->opacity()).arg(originOut.x()).arg(originOut.y())
					                    .arg(outgoing.tile->width()).arg(outgoing.tile->height())
					                    .arg(gridW).arg(gridH)
					                    .arg(outgoing.tile->scale()).arg(outgoing.header->height())
					                    .arg(outgoing.tile->isEnabled())
					                    .arg(outgoing.tile->z()).arg(incoming.tile->z())
					                    .arg(focusInOutgoing));
				}
			}
		};

		{
			QObject observer;
			connect(f.workspace.get(), &Workspace::zoomedChanged, &observer, [&] {
				if(f.workspace->zoomedId() == targetId)
				{
					recording = true;
					recordSample("zoomedChanged");
				}
			});
			connect(incoming.tile.data(), &QQuickItem::opacityChanged, &observer, [&] {
				if(recording)
				{
					recordSample("incoming.opacityChanged");
				}
			});
			connect(outgoing.tile.data(), &QQuickItem::opacityChanged, &observer, [&] {
				if(recording)
				{
					recordSample("outgoing.opacityChanged");
				}
			});
			connect(window, &QQuickWindow::afterAnimating, &observer, [&] {
				if(recording)
				{
					++sampledFrames;
					recordSample("afterAnimating");
				}
			});

			if(viaOpenSession)
			{
				f.workspace->openSession(targetId);
			}
			else
			{
				f.workspace->zoomTile(targetId);
			}
			QTRY_VERIFY_WITH_TIMEOUT([&] {
				window->update();
				return recording && f.workspace->zoomedId() == targetId
				       && qFuzzyCompare(incoming.tile->opacity(), 1.0)
				       && qFuzzyCompare(outgoing.tile->opacity() + 1.0, 1.0)
				       && !outgoing.tile->isVisible()
				       && !incoming.tile->property("swapSnap").toBool()
				       && !outgoing.tile->property("swapSnap").toBool()
				       && !outgoing.tile->property("holdFullscreen").toBool();
			}(), 3000);
		}
		QVERIFY2(failures.isEmpty(), qPrintable(failures.join(u"\n"_s)));
		QVERIFY(sawIncomingVisible);
		QVERIFY(sampledFrames > 0);
		QTRY_VERIFY_WITH_TIMEOUT(isInside(window->activeFocusItem(), incoming.tile), 1500);
		QVERIFY(!isInside(window->activeFocusItem(), outgoing.tile));
	};

	// 1) Normal grid -> fullscreen zoom of A, settle with B hidden, then direct-switch A -> B via openSession.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		return f.workspace->zoomedId() == u"ses_b"_s
		       && qAbs(a.tile->width() - tileGrid->width()) <= 0.5
		       && !a.tile->property("resizingLayout").toBool()
		       && qFuzzyCompare(a.tile->opacity(), 1.0)
		       && !b.tile->isVisible() && qFuzzyCompare(b.tile->opacity() + 1.0, 1.0);
	}(), 3000);
	verifyDirectSwap(a, b, u"ses_c"_s, true);
	QCOMPARE(findByTypePrefix(b.tile, "SessionPane"), b.pane.data());
	QTRY_VERIFY(f.workspace->session(u"ses_c"_s) && f.workspace->session(u"ses_c"_s)->isForeground());

	// Stream content and scroll mid-way on B, then verify both survive unzoom + non-zero flick.contentY + direct swap.
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_c"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"a_stream_swap"_s},
	                                                                 {u"role"_s, u"assistant"_s},
	                                                                 {u"time"_s, 999},
	                                                                 {u"parts"_s, QJsonArray()}}}}}});
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_c"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"delta"_s},
	                                      {u"message_id"_s, u"a_stream_swap"_s},
	                                      {u"index"_s, 0},
	                                      {u"delta"_s, QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Stream survives zoom swap"_s}}}}}});
	const auto hasStreamText = [&](const QString& sessionId, const QString& needle) {
		ChatSession* session = f.workspace->session(sessionId);
		if(session == nullptr)
		{
			return false;
		}
		QAbstractItemModel* model = session->blocks();
		for(int r = 0; r < model->rowCount(); ++r)
		{
			if(model->index(r, 0).data(refgui::session::ConversationModel::ContentRole).toString().contains(needle))
			{
				return true;
			}
		}
		return false;
	};
	QTRY_VERIFY(hasStreamText(u"ses_c"_s, u"Stream survives zoom swap"_s));
	b.chat->setProperty("following", false);
	QTRY_VERIFY(b.chat->property("maxContentY").toReal() > b.chat->property("minContentY").toReal() + 120.0);
	const qreal minChatY = b.chat->property("minContentY").toReal();
	const qreal maxChatY = b.chat->property("maxContentY").toReal();
	b.chat->setProperty("contentY", minChatY + (maxChatY - minChatY) * 0.4);
	QTRY_VERIFY(!b.chat->property("following").toBool() && !b.chat->property("atYEnd").toBool());

	// 2) Repeat with non-zero flick.contentY and zoomTile().
	f.workspace->unzoom();
	QTRY_VERIFY_WITH_TIMEOUT(f.workspace->zoomedId().isEmpty() && !b.tile->property("travelling").toBool() && tilesOnTheGrid(window->contentItem(), tileGrid), 3000);
	flick->setProperty("contentY", 100.0);
	QCOMPARE(flick->property("contentY").toReal(), 100.0);
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		return f.workspace->zoomedId() == u"ses_b"_s
		       && qAbs(a.tile->width() - tileGrid->width()) <= 0.5
		       && !a.tile->property("resizingLayout").toBool()
		       && qFuzzyCompare(a.tile->opacity(), 1.0)
		       && !b.tile->isVisible() && qFuzzyCompare(b.tile->opacity() + 1.0, 1.0);
	}(), 3000);
	QCOMPARE(flick->property("contentY").toReal(), 100.0);
	verifyDirectSwap(a, b, u"ses_c"_s, false);
	QTRY_VERIFY(f.workspace->session(u"ses_c"_s) && f.workspace->session(u"ses_c"_s)->isForeground());
	QCOMPARE(flick->property("contentY").toReal(), 100.0);
	QCOMPARE(findByTypePrefix(a.tile, "SessionPane"), a.pane.data());
	QCOMPARE(findByTypePrefix(b.tile, "SessionPane"), b.pane.data());
	QVERIFY(!b.chat->property("following").toBool());
	QVERIFY(!b.chat->property("atYEnd").toBool());
	QVERIFY(b.chat->property("contentY").toReal() > b.chat->property("minContentY").toReal() + 10.0);
	QVERIFY(hasStreamText(u"ses_c"_s, u"Stream survives zoom swap"_s));
	QVERIFY2(warningSpy.isEmpty(), "Zoomed tile direct switch emitted QML warnings");
}

void TestMainWindow::zoomedTileSwapCanReverseAndUnzoom()
{
	MainFixture f;
	qint64 createdAt = 30;
	for(const QString& id : {u"ses_c"_s, u"ses_d"_s, u"ses_e"_s})
	{
		f.stub.add(id, ++createdAt);
		f.stub.setMessages(id, manyMessagesJson());
	}

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1200, 640);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);

	const auto findTileById = [&](const QString& sessionId) -> QQuickItem* {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("sessionId").toString() == sessionId && !candidate->property("leaving").toBool())
			{
				return candidate;
			}
		}
		return nullptr;
	};
	const auto isInside = [](const QQuickItem* item, const QQuickItem* ancestor) {
		for(const QQuickItem* cur = item; cur != nullptr; cur = cur->parentItem())
		{
			if(cur == ancestor)
			{
				return true;
			}
		}
		return false;
	};
	const auto headerOf = [](QQuickItem* tile) -> QQuickItem* {
		if(tile == nullptr)
		{
			return nullptr;
		}
		for(QQuickItem* child : tile->childItems())
		{
			if(QByteArray(child->metaObject()->className()).startsWith("QQuickRectangle"))
			{
				for(QQuickItem* inner : child->childItems())
				{
					if(QByteArray(inner->metaObject()->className()).startsWith("QQuickRectangle"))
					{
						return inner;
					}
				}
			}
		}
		return nullptr;
	};
	const auto allSwapsClean = [&]() {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* t : tiles)
		{
			if(t->property("leaving").toBool())
			{
				continue;
			}
			if(t->property("swapSnap").toBool() || t->property("holdFullscreen").toBool() || t->property("swapArmed").toBool())
			{
				return false;
			}
		}
		return !tiles.isEmpty();
	};

	QPointer<QQuickItem> tileA;
	QPointer<QQuickItem> tileB;
	QPointer<QQuickItem> tileC;
	QPointer<QQuickItem> tileD;
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		tileA = findTileById(u"ses_b"_s);
		tileB = findTileById(u"ses_c"_s);
		tileC = findTileById(u"ses_d"_s);
		tileD = findTileById(u"ses_e"_s);
		return tileA && tileB && tileC && tileD
		       && tileA->property("arrived").toBool() && tileB->property("arrived").toBool()
		       && tileC->property("arrived").toBool() && tileD->property("arrived").toBool()
		       && !tileA->property("resizingLayout").toBool() && !tileB->property("resizingLayout").toBool()
		       && !tileC->property("resizingLayout").toBool() && !tileD->property("resizingLayout").toBool();
	}(), 3000);
	QVERIFY(tileA->width() < tileGrid->width() - 100.0);
	QVERIFY(tileB->width() < tileGrid->width() - 100.0);
	QPointer<QQuickItem> paneA = findByTypePrefix(tileA, "SessionPane");
	QPointer<QQuickItem> paneB = findByTypePrefix(tileB, "SessionPane");
	QPointer<QQuickItem> paneC = findByTypePrefix(tileC, "SessionPane");
	QPointer<QQuickItem> headerC = headerOf(tileC);
	QVERIFY(paneA && paneB && paneC && headerC);

	// 1) Reverse switch mid-crossfade (A -> B -> A): A never drops back to its narrow grid slot.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY_WITH_TIMEOUT(f.workspace->zoomedId() == u"ses_b"_s && qAbs(tileA->width() - tileGrid->width()) <= 0.5 && !tileA->property("resizingLayout").toBool() && !tileB->isVisible(), 3000);
	{
		QStringList failures;
		bool reversed = false;
		QObject observer;
		const auto checkReverse = [&](const char* phase) {
			const qreal gridW = tileGrid->width();
			if(tileA->opacity() > 0.0)
			{
				const qreal layoutW = paneA->property("layoutWidth").toReal();
				if(qAbs(tileA->width() - gridW) > 0.5 || qAbs(layoutW - gridW) > 1.0 || tileA->property("resizingLayout").toBool())
				{
					failures.append(u"[%1] reverse A width=%2 layoutW=%3 gridW=%4 resizing=%5"_s
					                    .arg(QString::fromLatin1(phase)).arg(tileA->width()).arg(layoutW).arg(gridW).arg(tileA->property("resizingLayout").toBool()));
				}
			}
		};
		connect(f.workspace.get(), &Workspace::zoomedChanged, &observer, [&] {
			checkReverse("zoomedChanged");
			if(!reversed && f.workspace->zoomedId() == u"ses_c"_s)
			{
				reversed = true;
				QTimer::singleShot(0, &observer, [&] { f.workspace->zoomTile(u"ses_b"_s); });
			}
		});
		connect(tileA.data(), &QQuickItem::opacityChanged, &observer, [&] { checkReverse("tileA.opacityChanged"); });
		connect(window, &QQuickWindow::afterAnimating, &observer, [&] { checkReverse("afterAnimating"); });
		f.workspace->zoomTile(u"ses_c"_s);
		QTRY_VERIFY_WITH_TIMEOUT([&] {
			window->update();
			return reversed && f.workspace->zoomedId() == u"ses_b"_s
			       && qFuzzyCompare(tileA->opacity(), 1.0) && !tileB->isVisible()
			       && allSwapsClean();
		}(), 3000);
		QVERIFY2(failures.isEmpty(), qPrintable(failures.join(u"\n"_s)));
	}
	QTRY_VERIFY_WITH_TIMEOUT(isInside(window->activeFocusItem(), tileA), 1500);

	// 2) Triple switch (A -> B -> C): C opens at full width from first frame, A and B cleanly fade out.
	{
		QStringList failures;
		bool switchedToC = false;
		bool sawCVisible = false;
		QObject observer;
		const auto checkC = [&](const char* phase) {
			if(!switchedToC || f.workspace->zoomedId() != u"ses_d"_s)
			{
				return;
			}
			const qreal gridW = tileGrid->width();
			if(tileC->opacity() > 0.0)
			{
				sawCVisible = true;
				const qreal layoutW = paneC->property("layoutWidth").toReal();
				if(qAbs(tileC->width() - gridW) > 0.5 || qAbs(layoutW - gridW) > 1.0 || qAbs(tileC->scale() - 1.0) > 0.001
				   || headerC->height() > 0.5 || paneC->property("layoutCompact").toBool() || tileC->property("resizingLayout").toBool())
				{
					failures.append(u"[%1] triple C width=%2 layoutW=%3 gridW=%4 scale=%5 headerH=%6 compact=%7 resizing=%8"_s
					                    .arg(QString::fromLatin1(phase)).arg(tileC->width()).arg(layoutW).arg(gridW)
					                    .arg(tileC->scale()).arg(headerC->height())
					                    .arg(paneC->property("layoutCompact").toBool()).arg(tileC->property("resizingLayout").toBool()));
				}
			}
		};
		connect(f.workspace.get(), &Workspace::zoomedChanged, &observer, [&] {
			if(!switchedToC && f.workspace->zoomedId() == u"ses_c"_s)
			{
				switchedToC = true;
				QTimer::singleShot(0, &observer, [&] { f.workspace->zoomTile(u"ses_d"_s); });
			}
			checkC("zoomedChanged");
		});
		connect(tileC.data(), &QQuickItem::opacityChanged, &observer, [&] { checkC("tileC.opacityChanged"); });
		connect(window, &QQuickWindow::afterAnimating, &observer, [&] { checkC("afterAnimating"); });
		f.workspace->zoomTile(u"ses_c"_s);
		QTRY_VERIFY_WITH_TIMEOUT([&] {
			window->update();
			return switchedToC && f.workspace->zoomedId() == u"ses_d"_s
			       && qFuzzyCompare(tileC->opacity(), 1.0) && !tileA->isVisible() && !tileB->isVisible()
			       && allSwapsClean();
		}(), 3000);
		QVERIFY2(failures.isEmpty(), qPrintable(failures.join(u"\n"_s)));
		QVERIFY(sawCVisible);
	}
	QTRY_VERIFY_WITH_TIMEOUT(isInside(window->activeFocusItem(), tileC), 1500);

	// 3) Unzoom mid-crossfade restores every live tile cleanly to its grid slot.
	{
		bool unzoomed = false;
		QObject observer;
		connect(f.workspace.get(), &Workspace::zoomedChanged, &observer, [&] {
			if(!unzoomed && f.workspace->zoomedId() == u"ses_b"_s)
			{
				unzoomed = true;
				QTimer::singleShot(0, &observer, [&] { f.workspace->unzoom(); });
			}
		});
		f.workspace->zoomTile(u"ses_b"_s);
		QTRY_VERIFY_WITH_TIMEOUT(unzoomed && f.workspace->zoomedId().isEmpty(), 3000);
	}
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		window->update();
		return !tileGrid->property("zoomed").toBool() && allSwapsClean()
		       && !tileA->property("travelling").toBool() && !tileC->property("travelling").toBool()
		       && qFuzzyCompare(tileA->opacity(), 1.0) && qFuzzyCompare(tileB->opacity(), 1.0)
		       && qFuzzyCompare(tileC->opacity(), 1.0) && qFuzzyCompare(tileD->opacity(), 1.0)
		       && tileA->isEnabled() && tileB->isEnabled() && tileC->isEnabled() && tileD->isEnabled()
		       && tilesOnTheGrid(window->contentItem(), tileGrid);
	}(), 3000);

	// 4) Concurrent sidebar toggle during A -> B direct swap keeps full width and releases snap once sidebar settles.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY_WITH_TIMEOUT(f.workspace->zoomedId() == u"ses_b"_s && qAbs(tileA->width() - tileGrid->width()) <= 0.5 && !tileA->property("resizingLayout").toBool() && !tileB->isVisible(), 3000);
	f.workspace->commands()->run(u"sidebar"_s);
	QTRY_VERIFY(tileGrid->property("sidebarAnimating").toBool());
	{
		QStringList failures;
		bool recording = false;
		QObject observer;
		const auto checkSidebarSwap = [&](const char* phase) {
			if(!recording || tileB->opacity() <= 0.0)
			{
				return;
			}
			const qreal gridW = tileGrid->width();
			const qreal layoutW = paneB->property("layoutWidth").toReal();
			if(qAbs(tileB->width() - gridW) > 1.0 || qAbs(layoutW - gridW) > 1.5
			   || paneB->property("layoutCompact").toBool() || tileB->property("resizingLayout").toBool())
			{
				failures.append(u"[%1] sidebar swap B width=%2 layoutW=%3 gridW=%4 compact=%5 resizing=%6"_s
				                    .arg(QString::fromLatin1(phase)).arg(tileB->width()).arg(layoutW).arg(gridW)
				                    .arg(paneB->property("layoutCompact").toBool()).arg(tileB->property("resizingLayout").toBool()));
			}
		};
		connect(f.workspace.get(), &Workspace::zoomedChanged, &observer, [&] {
			if(f.workspace->zoomedId() == u"ses_c"_s)
			{
				recording = true;
				checkSidebarSwap("zoomedChanged");
			}
		});
		connect(tileB.data(), &QQuickItem::opacityChanged, &observer, [&] { checkSidebarSwap("tileB.opacityChanged"); });
		connect(window, &QQuickWindow::afterAnimating, &observer, [&] { checkSidebarSwap("afterAnimating"); });
		f.workspace->zoomTile(u"ses_c"_s);
		QTRY_VERIFY_WITH_TIMEOUT([&] {
			window->update();
			return recording && f.workspace->zoomedId() == u"ses_c"_s
			       && !tileGrid->property("sidebarAnimating").toBool()
			       && qFuzzyCompare(tileB->opacity(), 1.0) && !tileA->isVisible()
			       && allSwapsClean();
		}(), 3000);
		QVERIFY2(failures.isEmpty(), qPrintable(failures.join(u"\n"_s)));
	}
	QVERIFY(qAbs(tileB->property("settledLayoutWidth").toReal() - tileGrid->width()) <= 1.0);
	f.workspace->commands()->run(u"sidebar"_s);
	QTRY_VERIFY_WITH_TIMEOUT(!tileGrid->property("sidebarAnimating").toBool() && qAbs(tileB->width() - tileGrid->width()) <= 1.0, 3000);

	// 5) Attach failure during direct swap clears zoom and restores tiles cleanly to the grid.
	f.stub.failForegroundAttachIds.insert(u"ses_e"_s);
	{
		bool sawTargetZoomed = false;
		QObject observer;
		connect(f.workspace.get(), &Workspace::zoomedChanged, &observer, [&] {
			if(f.workspace->zoomedId() == u"ses_e"_s)
			{
				sawTargetZoomed = true;
			}
		});
		f.workspace->zoomTile(u"ses_e"_s);
		QTRY_VERIFY_WITH_TIMEOUT([&] {
			window->update();
			return sawTargetZoomed && f.workspace->zoomedId().isEmpty() && !tileGrid->property("zoomed").toBool()
			       && allSwapsClean() && !tileD->property("travelling").toBool()
			       && tilesOnTheGrid(window->contentItem(), tileGrid);
		}(), 3000);
	}
	f.stub.failForegroundAttachIds.clear();

	// 6) Target removed mid-swap leaves no stuck hold/snap on remaining tiles.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY_WITH_TIMEOUT(f.workspace->zoomedId() == u"ses_b"_s && qAbs(tileA->width() - tileGrid->width()) <= 0.5 && !tileA->property("resizingLayout").toBool(), 3000);
	{
		bool removed = false;
		QObject observer;
		connect(f.workspace.get(), &Workspace::zoomedChanged, &observer, [&] {
			if(!removed && f.workspace->zoomedId() == u"ses_e"_s)
			{
				removed = true;
				QTimer::singleShot(0, &observer, [&] { f.stub.removeSession(u"ses_e"_s); });
			}
		});
		f.workspace->zoomTile(u"ses_e"_s);
		QTRY_VERIFY_WITH_TIMEOUT(removed && f.workspace->zoomedId().isEmpty(), 3000);
	}
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		window->update();
		return !tileGrid->property("zoomed").toBool() && allSwapsClean()
		       && !tileA->property("travelling").toBool()
		       && tilesOnTheGrid(window->contentItem(), tileGrid);
	}(), 3000);

	// 7) Leaving split view mid-swap hands over cleanly and preserves activeZoomedId until fade-out; re-entering restores grid.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_VERIFY_WITH_TIMEOUT(f.workspace->zoomedId() == u"ses_b"_s && qAbs(tileA->width() - tileGrid->width()) <= 0.5 && !tileA->property("resizingLayout").toBool(), 3000);
	{
		bool left = false;
		QObject observer;
		connect(f.workspace.get(), &Workspace::zoomedChanged, &observer, [&] {
			if(!left && f.workspace->zoomedId() == u"ses_c"_s)
			{
				left = true;
				QTimer::singleShot(0, &observer, [&] { f.workspace->toggleSplit(); });
			}
		});
		f.workspace->zoomTile(u"ses_c"_s);
		QTRY_VERIFY_WITH_TIMEOUT(left && !f.workspace->isSplitView(), 3000);
	}
	QCOMPARE(f.workspace->currentId(), u"ses_c"_s);
	QCOMPARE(tileGrid->property("activeZoomedId").toString(), u"ses_c"_s);
	QTRY_VERIFY_WITH_TIMEOUT(!tileGrid->isVisible(), 3000);

	f.workspace->toggleSplit();
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		window->update();
		return f.workspace->isSplitView() && tileGrid->property("activeZoomedId").toString().isEmpty()
		       && allSwapsClean() && tilesOnTheGrid(window->contentItem(), tileGrid);
	}(), 3000);
	QVERIFY2(warningSpy.isEmpty(), "Zoomed tile swap reverse/unzoom/interrupt emitted QML warnings");
}

void TestMainWindow::composerAndUserBlockHighlightImageTokensAndAgentVariantSelects()
{
	MainFixture f;
	f.stub.setMessages(u"ses_b"_s, QJsonArray{
		QJsonObject{{u"id"_s, u"u_img"_s},
		            {u"role"_s, u"user"_s},
		            {u"time"_s, 1},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"[Image 1] inspect this"_s}, {u"time"_s, 1}}}}},
	});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	f.stub.setModels(QJsonArray{
		QJsonObject{{u"provider"_s, u"p"_s},
		            {u"provider_name"_s, u"Provider"_s},
		            {u"id"_s, u"m1"_s},
		            {u"name"_s, u"Model One"_s},
		            {u"variants"_s, QJsonArray{u"low"_s, u"medium"_s, u"high"_s}}},
	});
	f.stub.setConfigRawText(u"{\n  \"model\": \"p/m1\",\n  \"agent\": { \"build\": { \"model\": \"p/m1\" } }\n}\n"_s);
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.workspace->config()->models().size(), 1);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto hasTokenForegroundNoBg = [](const QTextDocument* doc, int pos) {
		if(!doc)
		{
			return false;
		}
		const QTextBlock block = doc->firstBlock();
		for(const QTextLayout::FormatRange& range : block.layout()->formats())
		{
			if(pos >= range.start && pos < range.start + range.length
			   && range.format.hasProperty(QTextFormat::ForegroundBrush)
			   && range.format.foreground().color().isValid())
			{
				return range.format.background().style() == Qt::NoBrush;
			}
		}
		return false;
	};
	const auto hasAnyForeground = [](const QTextDocument* doc, int pos) {
		if(!doc)
		{
			return false;
		}
		const QTextBlock block = doc->firstBlock();
		for(const QTextLayout::FormatRange& range : block.layout()->formats())
		{
			if(pos >= range.start && pos < range.start + range.length
			   && range.format.hasProperty(QTextFormat::ForegroundBrush))
			{
				return true;
			}
		}
		return false;
	};

	// 1) UserBlock highlights [Image 1] with foreground color and no background brush.
	QQuickItem* userBlock = nullptr;
	QQuickItem* userProse = nullptr;
	QTRY_VERIFY([&] {
		userBlock = findByTypePrefix(window->contentItem(), "UserBlock_QMLTYPE");
		if(!userBlock)
		{
			return false;
		}
		userProse = findItem(userBlock, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE")
			       && item->property("text").toString().startsWith(u"[Image 1]"_s);
		});
		return userProse != nullptr;
	}());
	auto* userDocWrap = userProse->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(userDocWrap);
	QTRY_VERIFY(hasTokenForegroundNoBg(userDocWrap->textDocument(), 0));
	QVERIFY(hasTokenForegroundNoBg(userDocWrap->textDocument(), 8));
	QVERIFY(!hasAnyForeground(userDocWrap->textDocument(), 10));

	// 2) Composer highlights [Image 1] with foreground color and no background brush.
	auto* composerItem = findByTypePrefix(window->contentItem(), "Composer");
	QVERIFY(composerItem);
	QMetaObject::invokeMethod(composerItem, "focusInput");
	QQuickItem* textArea = nullptr;
	QTRY_VERIFY([&] {
		textArea = qobject_cast<QQuickItem*>(window->activeFocusItem());
		return textArea != nullptr && textArea->hasActiveFocus();
	}());
	QImage img(4, 4, QImage::Format_RGB32);
	img.fill(Qt::green);
	QGuiApplication::clipboard()->setImage(img);
	QVERIFY(f.workspace->current()->composer()->pasteFromClipboard());
	typeAsciiText(window, u"hello"_s);
	QCOMPARE(f.workspace->current()->composer()->text(), u"[Image 1] hello"_s);
	auto* composerDocWrap = textArea->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(composerDocWrap);
	QVERIFY(!hasAnyForeground(composerDocWrap->textDocument(), 0));
	QVERIFY(!hasAnyForeground(composerDocWrap->textDocument(), 8));

	QQuickItem* tokenOverlay = findItem(composerItem, [](QQuickItem* item) {
		return item->objectName() == u"composerTokenOverlay"_s;
	});
	QVERIFY(tokenOverlay);
	QVERIFY(tokenOverlay->isVisible());
	QCOMPARE(tokenOverlay->property("text").toString(), u"[Image 1] hello"_s);
	auto* overlayDocWrap = tokenOverlay->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(overlayDocWrap);
	QTRY_VERIFY(hasTokenForegroundNoBg(overlayDocWrap->textDocument(), 0));
	QTRY_VERIFY(hasTokenForegroundNoBg(overlayDocWrap->textDocument(), 8));
	QVERIFY(!hasAnyForeground(overlayDocWrap->textDocument(), 10));
	// 3) ConfigAgentsSection variant SelectField populates from model variants and selects a variant.
	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"agents"_s));
	QCoreApplication::processEvents();
	QQuickItem* agentsSection = findByName(configDialog, u"configAgentsSection"_s);
	QVERIFY(agentsSection);
	QMetaObject::invokeMethod(agentsSection, "setExpanded", Q_ARG(QVariant, u"builtin:build"_s), Q_ARG(QVariant, true));
	QCoreApplication::processEvents();

	QQuickItem* variantSelect = findByName(agentsSection, u"agentVariantSelect_build"_s);
	QVERIFY(variantSelect);
	QCOMPARE(variantSelect->property("placeholderText").toString(), u"Default"_s);
	const QVariantList opts = variantSelect->property("normalizedOptions").toList();
	QStringList optionValues;
	for(const QVariant& entry : opts)
	{
		optionValues.append(entry.toMap().value(u"value"_s).toString());
	}
	QVERIFY(optionValues.contains(u"low"_s));
	QVERIFY(optionValues.contains(u"medium"_s));
	QVERIFY(optionValues.contains(u"high"_s));

	QMetaObject::invokeMethod(variantSelect, "openPopup");
	QObject* variantPopup = nullptr;
	for(QObject* ch : variantSelect->children())
	{
		if(ch->objectName() == u"selectPopup"_s)
		{
			variantPopup = ch;
			break;
		}
	}
	QVERIFY(variantPopup);
	QTRY_VERIFY(variantPopup->property("opened").toBool());
	QMetaObject::invokeMethod(variantSelect, "chooseOption", Q_ARG(QVariant, u"high"_s));
	QCOMPARE(variantSelect->property("value").toString(), u"high"_s);
	QCOMPARE(f.workspace->configEditor()->valueAt({u"agent"_s, u"build"_s, u"variant"_s}).toString(), u"high"_s);
	QVERIFY2(warningSpy.isEmpty(), "Image token highlighting or agent variant SelectField emitted QML warnings");
}

void TestMainWindow::splitUnfocusClampsScrollAndTileHeaderHasNoBindingLoop()
{
	MainFixture f;
	const QString longTitle = u"Very long split tile session title that forces header text elision beside the root chip"_s;
	f.stub.setSession(u"ses_a"_s, sessionInfoJson(u"ses_a"_s, {.title = longTitle, .createdAt = 1, .attached = 1}));
	f.stub.setSession(u"ses_b"_s, sessionInfoJson(u"ses_b"_s, {.title = longTitle, .createdAt = 2, .parent = u"ses_a"_s}));
	f.stub.setSession(u"ses_c"_s, sessionInfoJson(u"ses_c"_s, {.title = longTitle, .createdAt = 3}));
	f.stub.setMessages(u"ses_c"_s, manyMessagesJson());
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->sessions()->count(), 3);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1200, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QQuickItem* tileB = nullptr;
	QQuickItem* tileC = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		tileB = nullptr;
		tileC = nullptr;
		for(QQuickItem* candidate : tiles)
		{
			const QString id = candidate->property("sessionId").toString();
			if(id == u"ses_b"_s && candidate->property("arrived").toBool())
			{
				tileB = candidate;
			}
			else if(id == u"ses_c"_s && candidate->property("arrived").toBool())
			{
				tileC = candidate;
			}
		}
		return tileB != nullptr && tileC != nullptr;
	}());

	QQuickItem* paneB = findByTypePrefix(tileB, "SessionPane");
	QQuickItem* chatB = findByTypePrefix(tileB, "ChatView");
	QQuickItem* statusLineB = findByTypePrefix(tileB, "StatusLine");
	QQuickItem* composerLoaderB = findItem(paneB, [](QQuickItem* item) { return item->objectName() == u"composerLoader"_s; });
	QQuickItem* chatC = findByTypePrefix(tileC, "ChatView");
	QVERIFY(paneB && chatB && statusLineB && composerLoaderB && chatC);
	QTRY_VERIFY(tileB->property("hasRoot").toBool() && tileB->property("rootName").toString() == longTitle);
	QTRY_VERIFY(chatB->property("maxContentY").toReal() > chatB->property("minContentY").toReal() + 100.0);
	QTRY_VERIFY(chatC->property("maxContentY").toReal() > chatC->property("minContentY").toReal() + 100.0);

	f.workspace->focusTile(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QTRY_VERIFY(paneB->property("composerShown").toBool() && composerLoaderB->height() > 0.0);
	QTRY_VERIFY(chatB->property("maxContentY").toReal() > chatB->property("minContentY").toReal() + 100.0);
	const qreal maxYBefore = chatB->property("maxContentY").toReal();
	chatB->setProperty("following", false);
	chatB->setProperty("contentY", maxYBefore);
	QTRY_VERIFY(!chatB->property("following").toBool());
	QTRY_VERIFY(qFuzzyCompare(chatB->property("contentY").toReal(), maxYBefore));

	// Unfocusing tile B smoothly animates composer box collapse instead of snapping to 0 on frame 0,
	// collapses composerLoader margin at rest, and clamps chatB scroll to the grown viewport.
	QQuickItem* composerB = findByTypePrefix(composerLoaderB, "Composer");
	QVERIFY(composerB);
	QQuickItem* boxB = findItem(composerB, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickRectangle")
		       && qFuzzyCompare(item->property("radius").toReal(), 18.0);
	});
	QVERIFY(boxB);
	QTRY_VERIFY(boxB->height() > 40.0 && qRound(boxB->height()) == qRound(boxB->property("fullHeight").toReal()));
	const qreal openBoxHeight = boxB->height();
	QVERIFY(openBoxHeight > 40.0);

	f.workspace->focusTile(u"ses_c"_s);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_c"_s);
	QTRY_VERIFY(!paneB->property("composerShown").toBool());
	// Animation starts from openBoxHeight rather than snapping to 0 on frame 0.
	QVERIFY(boxB->height() > 0.0);
	QTRY_COMPARE(composerLoaderB->height(), 0.0);
	QObject* composerAnchors = composerLoaderB->property("anchors").value<QObject*>();
	QVERIFY(composerAnchors);
	QCOMPARE(composerAnchors->property("bottomMargin").toReal(), 0.0);
	QTRY_VERIFY(std::abs(statusLineB->mapToItem(paneB, QPointF(0, statusLineB->height())).y() - paneB->height()) <= 0.5);
	QTRY_VERIFY(chatB->property("contentY").toReal() <= chatB->property("maxContentY").toReal() + 1.0);
	QTRY_VERIFY(chatB->property("contentY").toReal() >= chatB->property("minContentY").toReal() - 0.5);

	// Focusing tile B back animates boxB from 0 to fullHeight smoothly as well.
	f.workspace->focusTile(u"ses_b"_s);
	QTRY_VERIFY(paneB->property("composerShown").toBool());
	QVERIFY(boxB->height() < openBoxHeight);
	QTRY_COMPARE(qRound(boxB->height()), qRound(openBoxHeight));
	QVERIFY2(warningSpy.isEmpty(), "Split unfocus scroll clamp or Tile header with root chip emitted QML warnings");
}

void TestMainWindow::queueStripShowsQueuedPromptsAndCoexistsWithTileComposer()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 700);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	// 1) QueueEvent in single view reveals QueueStrip with height > 0 and displays the queued prompt.
	const QJsonObject queuedMsg{{u"id"_s, u"q_1"_s},
	                            {u"role"_s, u"user"_s},
	                            {u"time"_s, 100},
	                            {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
	                            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Follow-up task"_s}, {u"time"_s, 100}}}}};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"queue"_s}, {u"messages"_s, QJsonArray{queuedMsg}}}}});
	QTRY_COMPARE(f.workspace->current()->composer()->queueCount(), 1);

	QQuickItem* queueStrip = findByTypePrefix(window->contentItem(), "QueueStrip");
	QVERIFY(queueStrip);
	QTRY_VERIFY(queueStrip->isVisible());
	QTRY_COMPARE(qRound(queueStrip->height()), queueStrip->property("queueRowHeight").toInt());
	QQuickItem* rowText = findItem(queueStrip, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickText")
		       && item->property("text").toString() == u"Follow-up task"_s;
	});
	QVERIFY(rowText && rowText->isVisible());

	// 2) In split view, an unfocused tile with a queued prompt has zero extra bottom gap and box never covers QueueStrip.
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QQuickItem* tileB = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("sessionId").toString() == u"ses_b"_s && candidate->property("arrived").toBool())
			{
				tileB = candidate;
			}
		}
		return tileB != nullptr;
	}());
	QCOMPARE(f.workspace->focusedTileId(), QString());
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_b"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"queue"_s}, {u"messages"_s, QJsonArray{queuedMsg}}}}});
	QTRY_COMPARE(f.workspace->session(u"ses_b"_s)->composer()->queueCount(), 1);

	QQuickItem* paneB = findByTypePrefix(tileB, "SessionPane");
	QQuickItem* composerLoaderB = findItem(paneB, [](QQuickItem* item) { return item->objectName() == u"composerLoader"_s; });
	QQuickItem* composerB = findByTypePrefix(composerLoaderB, "Composer");
	QQuickItem* stripB = findByTypePrefix(composerB, "QueueStrip");
	QQuickItem* boxB = findItem(composerB, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickRectangle")
		       && qFuzzyCompare(item->property("radius").toReal(), 18.0);
	});
	QVERIFY(paneB && composerLoaderB && composerB && stripB && boxB);
	QTRY_COMPARE(qRound(stripB->height()), stripB->property("queueRowHeight").toInt());
	QTRY_COMPARE(qRound(composerLoaderB->height()), qRound(stripB->height()));
	QCOMPARE(qRound(boxB->height()), 0);
	QVERIFY(boxB->y() >= stripB->height());

	// Focusing tile B animates boxB open below stripB + queueGap without ever overlapping stripB.
	f.workspace->focusTile(u"ses_b"_s);
	QTRY_VERIFY(boxB->height() > 20.0);
	QVERIFY(boxB->y() >= stripB->height());
	QTRY_COMPARE(qRound(boxB->y()), qRound(stripB->height() + composerB->property("queueGap").toReal()));
	QVERIFY2(warningSpy.isEmpty(), "QueueStrip or tile composer queue coexistence emitted QML warnings");
}

void TestMainWindow::markdownPreviewQueue()
{
	MainFixture f;
	QTRY_VERIFY(f.workspace->current()->previewsReady());
	f.stub.deferImages = true;
	ChatImageProvider provider([ws = QPointer<Workspace>(f.workspace.get())](const QString& sid) {
		return ws ? ws->session(sid) : nullptr;
	});
	const auto request = [&provider](const QString& mid, bool retry = false) {
		const QString key = u"ses_a/"_s + session::previewId(mid, 0, u"abc"_s) + (retry ? u"?retry=1"_s : QString());
		return std::unique_ptr<QQuickImageResponse>(provider.requestImageResponse(key, QSize(64, 64)));
	};
	const QString mid = u"old:reply"_s;
	auto& calls = f.stub.imageRequests;
	const auto obsolete = request(mid);
	QSignalSpy obsoleteDone(obsolete.get(), &QQuickImageResponse::finished);
	provider.evictMessages(u"ses_a"_s, {mid});
	QTRY_COMPARE(obsoleteDone.size(), 1);
	QVERIFY(!obsolete->errorString().isEmpty());
	QVERIFY(calls.isEmpty());

	const auto old = request(mid);
	const auto duplicate = request(mid);
	QSignalSpy oldDone(old.get(), &QQuickImageResponse::finished);
	QSignalSpy duplicateDone(duplicate.get(), &QQuickImageResponse::finished);
	QTRY_COMPARE(calls.size(), 1);
	provider.clearAll();
	const auto fresh = request(mid);
	QSignalSpy freshDone(fresh.get(), &QQuickImageResponse::finished);
	QTRY_COMPARE(oldDone.size(), 1);
	QTRY_COMPARE(duplicateDone.size(), 1);
	QTRY_COMPARE(calls.size(), 2);
	QImage image(128, 80, QImage::Format_RGB32);
	image.fill(Qt::green);
	QBuffer buffer;
	QVERIFY(buffer.open(QIODevice::WriteOnly));
	QVERIFY(image.save(&buffer, "PNG"));
	const QString png = QString::fromLatin1(buffer.data().toBase64());
	f.stub.answerImage(calls.at(0), png); // late success cannot satisfy the new flight
	f.stub.answerImage(calls.at(1), png.left(32)); // valid magic, truncated payload
	QTRY_COMPARE(freshDone.size(), 1);
	QCOMPARE(fresh->errorString(), u"preview_invalid_image"_s);
	const auto cached = request(mid);
	QSignalSpy cachedDone(cached.get(), &QQuickImageResponse::finished);
	QTRY_COMPARE(cachedDone.size(), 1);
	QCOMPARE(cached->errorString(), fresh->errorString());
	QCOMPARE(calls.size(), 2);
	const auto retry = request(mid, true);
	QSignalSpy retryDone(retry.get(), &QQuickImageResponse::finished);
	QTRY_COMPARE(calls.size(), 3);
	f.stub.answerImage(calls.last(), png);
	QTRY_COMPARE(retryDone.size(), 1);
	QVERIFY(retry->errorString().isEmpty());

	const auto first = request(u"slow1"_s);
	const auto second = request(u"slow2"_s);
	QTRY_COMPARE(calls.size(), 5);
	bool visible = true;
	const auto hidden = request(u"hidden"_s);
	const auto checkVisibility = [&](QQuickImageResponse* response) {
		auto* consumer = dynamic_cast<PreviewRequest*>(response);
		QVERIFY(consumer);
		consumer->setVisibilityCheck([&visible] { return visible; });
	};
	checkVisibility(hidden.get());
	QSignalSpy hiddenDone(hidden.get(), &QQuickImageResponse::finished);
	const auto cancelled = request(u"cancelled"_s);
	const auto shared = request(u"shared"_s);
	checkVisibility(shared.get());
	const auto stillVisible = request(u"shared"_s);
	QSignalSpy visibleDone(stillVisible.get(), &QQuickImageResponse::finished);
	QCoreApplication::processEvents();
	QCOMPARE(calls.size(), 5);
	visible = false;
	cancelled->cancel();
	f.stub.answerImage(calls.at(3), png);
	f.stub.answerImage(calls.at(4), png);
	QTRY_COMPARE(hiddenDone.size(), 1);
	QCOMPARE(hidden->errorString(), u"preview_offscreen"_s);
	QTRY_COMPARE(calls.size(), 6);
	QCOMPARE(calls.last().value(u"image_id"_s).toString(), session::previewId(u"shared"_s, 0, u"abc"_s));
	f.stub.answerImage(calls.last(), png);
	QTRY_COMPARE(visibleDone.size(), 1);
	QVERIFY(stillVisible->errorString().isEmpty());
	provider.evictPreviews(u"ses_b"_s);
	provider.evictPreviews(u"ses_a"_s, {u"old:reply:m10"_s});
	const auto retained = request(mid);
	QSignalSpy retainedDone(retained.get(), &QQuickImageResponse::finished);
	QTRY_COMPARE(retainedDone.size(), 1);
	QVERIFY(retained->errorString().isEmpty());
	QCOMPARE(calls.size(), 6);
	provider.evictPreviews(u"ses_a"_s, {u"old:reply:m0"_s});
	const auto changed = request(mid);
	QSignalSpy changedDone(changed.get(), &QQuickImageResponse::finished);
	QTRY_COMPARE(calls.size(), 7);
	f.stub.answerImage(calls.last(), png);
	QTRY_COMPARE(changedDone.size(), 1);
}

void TestMainWindow::markdownPreviewFailureLifetime()
{
	MainFixture f;
	const auto a = u"ses_a"_s;
	const auto b = u"ses_b"_s;
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->session(a) && f.workspace->session(a)->previewsReady());
	QTRY_VERIFY(f.workspace->session(b) && f.workspace->session(b)->previewsReady());
	ChatImageProvider provider([ws = QPointer<Workspace>(f.workspace.get())](const QString& sid) {
		return ws ? ws->session(sid) : nullptr;
	});
	const auto key = [&](int part, int source) { return a + u'/' + session::previewId(u"a:b"_s, part, QString::number(source)); };
	const auto request = [&](const QString& url, int size = 64) {
		return std::unique_ptr<QQuickImageResponse>(provider.requestImageResponse(url, QSize(size, size)));
	};
	const QString first = key(1, 0);
	const QString other = b + u'/' + session::previewId(u"a:b"_s, 1, u"0"_s);
	const auto denied = u"preview_permission"_s;
	const auto timeout = u"preview_timeout"_s;
	auto& calls = f.stub.imageRequests;
	f.stub.imageFailure = denied;
	constexpr int Batch = 1025;
	int completed = 0;
	QObject batch;
	for(int i = 0; i < Batch; ++i)
	{
		auto* reply = request(key(1, i)).release();
		reply->setParent(&batch);
		connect(reply, &QQuickImageResponse::finished, &batch, [&, reply] {
			QCOMPARE(reply->errorString(), denied);
			++completed;
		});
	}
	QTRY_COMPARE_WITH_TIMEOUT(completed, Batch, 30000);
	QCOMPARE(calls.size(), Batch);
	const auto check = [&](const QString& url, const QString& expected, int count) {
		const auto result = request(url, 128);
		QSignalSpy done(result.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE(done.size(), 1);
		QCOMPARE(result->errorString(), expected);
		QCOMPARE(calls.size(), count);
	};
	check(first + u"?view=test&refresh=2"_s, denied, Batch);
	check(first, denied, Batch);
	check(key(10, 0), denied, Batch + 1);
	check(other, denied, Batch + 2);
	f.stub.imageFailure.clear();
	f.stub.deferImages = true;
	const auto busy1 = request(key(1, Batch));
	const auto busy2 = request(key(1, Batch + 1));
	QTRY_COMPARE(calls.size(), Batch + 4);
	const QString retry = first + u"?retry=1"_s;
	const auto cancelled = request(retry);
	const auto observer = request(first);
	QCoreApplication::processEvents();
	cancelled->cancel();
	f.fake.fail(calls.at(Batch + 2), u"failed"_s, timeout);
	f.fake.fail(calls.at(Batch + 3), u"failed"_s, timeout);
	QTRY_COMPARE(busy1->errorString(), timeout);
	QTRY_COMPARE(busy2->errorString(), timeout);
	QTRY_COMPARE(observer->errorString(), denied);
	check(first, denied, Batch + 4);
	const auto retry1 = request(retry);
	const auto retry2 = request(first);
	QTRY_COMPARE(calls.size(), Batch + 5);
	f.fake.fail(calls.last(), u"failed"_s, timeout);
	QTRY_COMPARE(retry1->errorString(), timeout);
	QTRY_COMPARE(retry2->errorString(), timeout);
	check(first, timeout, Batch + 5);

	QImage image(120, 80, QImage::Format_RGB32);
	image.fill(Qt::blue);
	QBuffer buffer;
	QVERIFY(buffer.open(QIODevice::WriteOnly));
	QVERIFY(image.save(&buffer, "PNG"));
	f.stub.imageData = QString::fromLatin1(buffer.data().toBase64());
	f.stub.deferImages = false;
	check(retry, {}, Batch + 6);
	check(first, {}, Batch + 6);
	check(key(1, 1), denied, Batch + 6);
	provider.evictPreviews(a, {u"a:b:m1"_s});
	check(key(10, 0), denied, Batch + 6);
	check(other, denied, Batch + 6);
	check(key(1, 1), {}, Batch + 7);
	provider.evictMessages(a, {u"a:b"_s});
	check(key(10, 0), {}, Batch + 8);
	check(other, denied, Batch + 8);
	f.stub.deferImages = true;
	const auto old = request(other + u"?retry=1"_s);
	QTRY_COMPARE(calls.size(), Batch + 9);
	provider.clearAll();
	const auto fresh = request(other);
	QSignalSpy freshDone(fresh.get(), &QQuickImageResponse::finished);
	QTRY_COMPARE(calls.size(), Batch + 10);
	f.fake.fail(calls.at(Batch + 8), u"stale"_s, timeout);
	f.stub.answerImage(calls.last(), f.stub.imageData);
	QTRY_COMPARE(freshDone.size(), 1);
	QVERIFY(!old->errorString().isEmpty());
	QVERIFY(fresh->errorString().isEmpty());
	check(other, {}, Batch + 10);
}

void TestMainWindow::markdownPreviewSharedRetry()
{
	MainFixture f;
	const QString markdown = u"![above](abc)\n\n```\ncode\n```\n\n![below](abc)"_s;
	const QJsonObject part{{u"type"_s, u"text"_s}, {u"text"_s, markdown}, {u"time"_s, 2}};
	f.stub.setMessages(u"ses_b"_s, {QJsonObject{{u"id"_s, u"both"_s}, {u"role"_s, u"assistant"_s},
	                                                    {u"time"_s, 2}, {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{part}}}});
	f.stub.deferImages = true;
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	ChatSession* chat = f.workspace->current();
	const auto indexed = chat->allImages();
	QCOMPARE(indexed.size(), 2);
	QVERIFY(f.stub.imageRequests.isEmpty());
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& sid) {
		return ws ? ws->session(sid) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> root(component.create());
	auto* window = qobject_cast<QQuickWindow*>(root.get());
	QVERIFY(window);
	window->resize(1100, 800);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	const auto document = [&](const QString& label) -> MarkdownDocument* {
		QQuickItem* prose = findItem(window->contentItem(), [&](QQuickItem* item) {
			return item->property("markdownSource").toString().contains(label);
		});
		return prose ? prose->findChild<MarkdownDocument*>() : nullptr;
	};
	const auto action = [&](const QString& label, const QString& suffix) {
		auto* doc = document(label);
		if(doc)
		{
			const auto actions = doc->imageActions();
			for(const auto& entry : actions)
			{
				const auto link = entry.toMap().value(u"link"_s).toString();
				if(link.endsWith(suffix))
					return link;
			}
		}
		return QString();
	};
	QTRY_COMPARE(f.stub.imageRequests.size(), 1);
	f.fake.fail(f.stub.imageRequests.first(), u"not allowed"_s, u"preview_permission"_s);
	QTRY_VERIFY(!action(u"above"_s, u"/retry"_s).isEmpty());
	QTRY_VERIFY(!action(u"below"_s, u"/retry"_s).isEmpty());
	QCOMPARE(chat->allImages(), indexed);
	QVERIFY(document(u"above"_s)->activateInlineImage(action(u"above"_s, u"/retry"_s)));
	QTRY_COMPARE(f.stub.imageRequests.size(), 2);
	QTRY_VERIFY(document(u"below"_s)->previewsPending());
	QImage image(160, 100, QImage::Format_RGB32);
	image.fill(Qt::red);
	QBuffer buffer;
	QVERIFY(buffer.open(QIODevice::WriteOnly));
	QVERIFY(image.save(&buffer, "PNG"));
	f.stub.answerImage(f.stub.imageRequests.last(), QString::fromLatin1(buffer.data().toBase64()));
	QTRY_VERIFY(!document(u"above"_s)->previewsPending() && !document(u"below"_s)->previewsPending());
	QVERIFY(action(u"below"_s, u"/retry"_s).isEmpty());
	QCOMPARE(f.stub.imageRequests.size(), 2);
	QPointer<QQuickItem> trigger = findItem(window->contentItem(), [](QQuickItem* item) {
		return item->objectName() == u"previewAction" && item->isVisible() && item->width() > 50;
	});
	QVERIFY(trigger);
	trigger->forceActiveFocus(Qt::TabFocusReason);
	QTest::keyClick(window, Qt::Key_Return);
	QTRY_VERIFY(findItem(window->contentItem(), [](QQuickItem* item) { return item->property("lightboxOpen").toBool(); }));
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(trigger && trigger->hasActiveFocus());
	f.fake.socket()->close();
	QTRY_VERIFY(!chat->previewsReady());
	QVERIFY(chat->allImages().isEmpty());
}

void TestMainWindow::markdownPreviewRetryScrolledAway_data()
{
	QTest::addColumn<bool>("succeeds");
	QTest::newRow("delayed success") << true;
	QTest::newRow("delayed failure") << false;
}

void TestMainWindow::markdownPreviewRetryScrolledAway()
{
	QFETCH(bool, succeeds);
	MainFixture f;
	const auto sid = u"ses_b"_s;
	const QString markdown = u"Long paragraph "_s.repeated(1200) + u"![retry](abc)"_s;
	const QJsonObject part{{u"type"_s, u"text"_s}, {u"text"_s, markdown}, {u"time"_s, 2}};
	f.stub.setMessages(sid, {QJsonObject{{u"id"_s, u"long"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2},
	                                     {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{part}}}});
	f.stub.deferImages = true;
	f.workspace->openSession(sid);
	QTRY_COMPARE(f.workspace->currentId(), sid);
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> root(component.create());
	auto* window = qobject_cast<QQuickWindow*>(root.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	auto& calls = f.stub.imageRequests;
	QTRY_COMPARE(calls.size(), 1);
	auto* view = findByTypePrefix(window->contentItem(), "ChatView");
	QVERIFY(view);
	QPointer<QQuickItem> prose = findItem(view, [&](QQuickItem* item) { return item->property("markdownSource").toString() == markdown; });
	QVERIFY(prose && prose->height() > 2 * view->height());
	QPointer<MarkdownDocument> doc = prose->findChild<MarkdownDocument*>();
	QVERIFY(doc);
	const auto retryLink = [&] {
		const QVariantList actions = doc->imageActions();
		for(const auto& action : actions)
		{
			const QString link = action.toMap().value(u"link"_s).toString();
			if(link.endsWith(u"/retry"))
				return link;
		}
		return QString();
	};
	f.fake.fail(calls.first(), u"timeout"_s, u"preview_timeout"_s);
	QTRY_VERIFY(doc && !retryLink().isEmpty());
	QVERIFY(doc->activateInlineImage(retryLink()));
	QTRY_COMPARE(calls.size(), 2);
	view->setProperty("following", false);
	QVERIFY(QMetaObject::invokeMethod(view, "positionViewAtBeginning"));
	QTest::qWait(240);
	QVERIFY(prose && prose->mapToItem(view, QPointF(0, prose->height())).y() > view->height());
	if(succeeds)
	{
		QImage image(120, 80, QImage::Format_RGB32);
		image.fill(Qt::blue);
		QBuffer buffer;
		QVERIFY(buffer.open(QIODevice::WriteOnly));
		QVERIFY(image.save(&buffer, "PNG"));
		f.stub.answerImage(calls.last(), QString::fromLatin1(buffer.data().toBase64()));
	}
	else
	{
		f.fake.fail(calls.last(), u"timeout"_s, u"preview_timeout"_s);
	}
	QTest::qWait(200);
	QVERIFY(doc && doc->previewsPending());
	QVERIFY(QMetaObject::invokeMethod(view, "jumpToEnd"));
	QTRY_VERIFY(calls.size() > 2 || (doc && !doc->previewsPending()));
	QCOMPARE(calls.size(), 2);
	QCOMPARE(retryLink().isEmpty(), succeeds);
}

void TestMainWindow::markdownPreviewLightboxGuards()
{
	MainFixture f;
	const auto sid = u"ses_b"_s;
	const auto message = [](const QString& label) {
		const QString source = u"!["_s + label + u"](abc)\n\n"_s + u"More text\n\n"_s.repeated(300);
		const QJsonObject part{{u"type"_s, u"text"_s}, {u"text"_s, source}, {u"time"_s, 2}};
		return QJsonObject{{u"id"_s, u"first"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2},
		                   {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{part}}};
	};
	f.stub.setMessages(sid, {message(u"original"_s)});
	f.workspace->openSession(sid);
	QTRY_COMPARE(f.workspace->currentId(), sid);
	ChatSession* chat = f.workspace->current();
	QTRY_VERIFY(chat->previewsReady());
	const auto images = chat->allImages();
	QCOMPARE(images.size(), 1);
	f.stub.deferImages = true;
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	auto* provider = new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	});
	engine.addImageProvider(u"chatimage"_s, provider);
	const auto occupy = [&](const QString& mid) {
		return std::unique_ptr<QQuickImageResponse>(provider->requestImageResponse(sid + u'/' + session::previewId(mid, 0, u"x"_s), {}));
	};
	const auto first = occupy(u"busy1"_s);
	const auto second = occupy(u"busy2"_s);
	QSignalSpy firstDone(first.get(), &QQuickImageResponse::finished);
	QSignalSpy secondDone(second.get(), &QQuickImageResponse::finished);
	QTRY_COMPARE(f.stub.imageRequests.size(), 2);
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> root(component.create());
	auto* window = qobject_cast<QQuickWindow*>(root.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	auto* pane = findByTypePrefix(window->contentItem(), "SessionPane");
	QVERIFY(pane);
	auto* chatView = findByTypePrefix(pane, "ChatView");
	QVERIFY(chatView);
	const auto open = [&] {
		QVERIFY(QMetaObject::invokeMethod(chatView, "imageClicked", Q_ARG(QVariant, images.first())));
		QTRY_VERIFY(pane->property("lightboxShowing").toBool());
	};
	open();
	auto* box = findByTypePrefix(pane, "Lightbox");
	QVERIFY(box);
	QTRY_VERIFY(!box->property("viewTicket").toString().isEmpty());
	QTest::qWait(150);
	pane->setOpacity(0);
	f.fake.fail(f.stub.imageRequests.at(0), u"busy"_s, u"preview_busy"_s);
	f.fake.fail(f.stub.imageRequests.at(1), u"busy"_s, u"preview_busy"_s);
	QTRY_COMPARE(firstDone.size(), 1);
	QTRY_COMPARE(secondDone.size(), 1);
	QTRY_VERIFY(box->property("viewTicket").toString().isEmpty());
	QTest::qWait(150);
	QCOMPARE(f.stub.imageRequests.size(), 2);
	pane->setOpacity(1);
	QTRY_COMPARE(f.stub.imageRequests.size(), 3);
	const auto id = session::previewId(u"first"_s, 0, u"abc"_s);
	QCOMPARE(f.stub.imageRequests.last().value(u"image_id"_s).toString(), id);
	QImage image(120, 80, QImage::Format_RGB32);
	image.fill(Qt::blue);
	QBuffer buffer;
	QVERIFY(buffer.open(QIODevice::WriteOnly));
	QVERIFY(image.save(&buffer, "PNG"));
	f.stub.answerImage(f.stub.imageRequests.last(), QString::fromLatin1(buffer.data().toBase64()));

	const auto ask = [&](const QString& call) {
		const QJsonObject option{{u"label"_s, u"Alpha"_s}, {u"description"_s, u"First"_s}, {u"default"_s, true}};
		const QJsonObject question{{u"header"_s, u"Test"_s}, {u"question"_s, u"Choose?"_s}, {u"options"_s, QJsonArray{option}},
		                           {u"multiple"_s, false}, {u"custom"_s, false}};
		f.stub.pushQuestion(sid, {{u"session_id"_s, sid}, {u"message_id"_s, u"msg_q"_s}, {u"call_id"_s, call},
		                          {u"questions"_s, QJsonArray{question}}, {u"time"_s, 1}});
		QTRY_VERIFY(chat->answerKeysActive());
	};
	const auto exerciseKeys = [&] {
		QTest::keyClick(window, Qt::Key_Return);
		QTest::keyClick(window, Qt::Key_Space);
		QVERIFY(pane->property("lightboxShowing").toBool());
		QTest::keyClick(window, Qt::Key_Escape);
		QTRY_VERIFY(!pane->property("lightboxShowing").toBool());
		QTRY_VERIFY(window->activeFocusItem() && window->activeFocusItem()->objectName() == u"permissionKeys");
		QVERIFY(chat->question()->isActive());
		QVERIFY(f.stub.questionReplies().isEmpty());
	};
	ask(u"during"_s);
	exerciseKeys();
	f.stub.pushQuestionResolved(sid, u"during"_s);
	QTRY_VERIFY(!chat->question()->isActive());
	ask(u"before"_s);
	open();
	exerciseKeys();
	open();
	const QJsonObject event{{u"type"_s, u"message"_s}, {u"message"_s, message(u"changed"_s)}};
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, sid}, {u"event"_s, event}});
	QTRY_VERIFY(!pane->property("lightboxShowing").toBool());
	QVERIFY(f.stub.questionReplies().isEmpty());
}

void TestMainWindow::markdownPreviewRestoresAnswerEditor()
{
	MainFixture f;
	const auto sid = u"ses_b"_s;
	const QJsonObject part{{u"type"_s, u"text"_s}, {u"text"_s, u"![picture](abc)"_s}, {u"time"_s, 2}};
	f.stub.setMessages(sid, {QJsonObject{{u"id"_s, u"reply"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2},
	                                     {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{part}}}});
	QImage image(120, 80, QImage::Format_RGB32);
	image.fill(Qt::blue);
	QBuffer buffer;
	QVERIFY(buffer.open(QIODevice::WriteOnly));
	QVERIFY(image.save(&buffer, "PNG"));
	f.stub.imageData = QString::fromLatin1(buffer.data().toBase64());
	f.workspace->openSession(sid);
	QTRY_COMPARE(f.workspace->currentId(), sid);
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> root(component.create());
	auto* window = qobject_cast<QQuickWindow*>(root.get());
	QVERIFY(window);
	window->resize(1100, 800);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	auto* pane = findByTypePrefix(window->contentItem(), "SessionPane");
	QVERIFY(pane);
	QPointer<QQuickItem> prose;
	const auto pictureReady = [&] {
		prose = findItem(pane, [](QQuickItem* item) { return item->property("markdownSource").toString() == u"![picture](abc)"; });
		auto* doc = prose ? prose->findChild<MarkdownDocument*>() : nullptr;
		return doc && !doc->previewsPending() && doc->imageActions().size() == 2;
	};
	QTRY_VERIFY(pictureReady());

	const QJsonObject option{{u"label"_s, u"Alpha"_s}, {u"description"_s, u"First"_s}, {u"default"_s, true}};
	const QJsonObject question{{u"header"_s, u"Test"_s}, {u"question"_s, u"Choose?"_s}, {u"options"_s, QJsonArray{option}},
	                           {u"multiple"_s, false}, {u"custom"_s, true}};
	f.stub.pushQuestion(sid, {{u"session_id"_s, sid}, {u"message_id"_s, u"msg_q"_s}, {u"call_id"_s, u"custom"_s},
	                          {u"questions"_s, QJsonArray{question}}, {u"time"_s, 1}});
	auto* prompt = f.workspace->current()->question();
	QTRY_VERIFY(prompt->isActive());
	QTRY_COMPARE(prompt->callId(), u"custom"_s);
	QTRY_VERIFY(f.workspace->current()->answerKeysActive());
	auto* dock = findItem(pane, [](QQuickItem* item) { return item->objectName() == u"sessionDock"_s; });
	auto* viewport = findItem(dock, [](QQuickItem* item) { return item->objectName() == u"questionViewport"_s; });
	QVERIFY(dock && viewport);
	const auto customRow = [pane] {
		return findItem(pane, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("QuestionRow") && item->property("custom").toBool();
		});
	};
	const auto center = [](QQuickItem* item) { return item->mapToScene(item->boundingRect().center()); };
	const auto clickableRow = [&]() -> QQuickItem* {
		auto* item = customRow();
		if(!item || !item->isVisible() || !item->isEnabled() || item->width() <= 0 || item->height() <= 0
		   || item->property("busy").toBool() || item->property("readOnly").toBool())
			return nullptr;
		const QPointF point = center(item).toPoint();
		for(auto* target : {item, viewport, dock, pane, window->contentItem()})
		{
			if(!target->contains(target->mapFromScene(point)))
				return nullptr;
		}
		return item;
	};

	// The card requests reveal after layout. Sample consecutive frames, not repeated polls in one frame.
	QPointer<QQuickItem> row;
	{
		QPointF previous;
		bool stable = false;
		QObject frameObserver;
		connect(window, &QQuickWindow::afterAnimating, &frameObserver, [&] {
			auto* current = clickableRow();
			const QPointF point = current ? center(current) : QPointF();
			stable = current && row == current && previous == point;
			row = current;
			previous = point;
		});
		const auto ready = [&] {
			if(stable && row && row == clickableRow() && center(row) == previous)
				return true;
			window->update();
			return false;
		};
		QTRY_VERIFY2(ready(), qPrintable(u"Custom row not stable in view; dock scrollable=%1"_s.arg(dock->property("scrollable").toBool())));
	}
	QSignalSpy activated(row.data(), SIGNAL(activated()));
	QVERIFY(activated.isValid());
	const QPoint point = center(row).toPoint();
	const bool scrollable = dock->property("scrollable").toBool();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, point);
	QTRY_VERIFY2(activated.size() == 1, qPrintable(u"Custom row activations=%1 at (%2,%3); dock scrollable=%4"_s
	                                                .arg(activated.size()).arg(point.x()).arg(point.y()).arg(scrollable)));
	QTRY_VERIFY(prompt->isEditing());
	// startCustom() can rebuild the row; keep the resulting editor through the preview.
	QPointer<QQuickItem> editor;
	QTRY_VERIFY([&] {
		editor = findByTypePrefix(customRow(), "QQuickTextInput");
		return editor && editor->hasActiveFocus();
	}());
	typeAsciiText(window, u"draft"_s);
	QCOMPARE(editor->property("text").toString(), u"draft"_s);
	QTRY_VERIFY(pictureReady());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, prose->mapToScene(QPointF(20, 25)).toPoint());
	QTRY_VERIFY(pane->property("lightboxShowing").toBool());
	auto* box = findByTypePrefix(pane, "Lightbox");
	QTRY_VERIFY(box && box->hasActiveFocus());
	QVERIFY(customRow() && !customRow()->isEnabled());
	// Accessible.onPressAction emits activated() without going through the tap handler.
	QVERIFY(QMetaObject::invokeMethod(customRow(), "activated"));
	QVERIFY(prompt->isEditing() && box->hasActiveFocus());
	QTest::keyClick(window, Qt::Key_Return);
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(editor && editor->hasActiveFocus());
	QVERIFY(f.stub.questionReplies().isEmpty());
	typeAsciiText(window, u"more"_s);
	QCOMPARE(editor->property("text").toString(), u"draftmore"_s);
	QTest::keyClick(window, Qt::Key_Return);
	QTRY_COMPARE(f.stub.questionReplies().size(), 1);
	QCOMPARE(f.stub.questionReplies().first().value(u"answers"_s).toArray(), (QJsonArray{QJsonValue(QJsonArray{u"draftmore"_s})}));
}

void TestMainWindow::markdownPreviewBlocksBackgroundActions()
{
	MainFixture f;
	const auto sid = u"ses_b"_s;
	const QJsonObject part{{u"type"_s, u"text"_s}, {u"text"_s, u"![picture](abc)"_s}, {u"time"_s, 2}};
	const QJsonObject tool{{u"type"_s, u"tool"_s}, {u"call_id"_s, u"permission"_s}, {u"name"_s, u"edit"_s},
	                       {u"input"_s, QJsonObject()}, {u"state"_s, u"awaiting_permission"_s}};
	f.stub.setMessages(sid, {QJsonObject{{u"id"_s, u"reply"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2},
	                                     {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{part}}},
	                         QJsonObject{{u"id"_s, u"waiting"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 4},
	                                     {u"parts"_s, QJsonArray{tool}}}});
	QImage image(120, 80, QImage::Format_RGB32);
	image.fill(Qt::blue);
	QBuffer buffer;
	QVERIFY(buffer.open(QIODevice::WriteOnly));
	QVERIFY(image.save(&buffer, "PNG"));
	f.stub.imageData = QString::fromLatin1(buffer.data().toBase64());
	f.workspace->openSession(sid);
	QTRY_COMPARE(f.workspace->currentId(), sid);
	QTRY_COMPARE(f.workspace->current()->permissionCount(), 1);
	auto* composer = f.workspace->current()->composer();
	composer->edit(u"draft"_s, 5);
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> root(component.create());
	auto* window = qobject_cast<QQuickWindow*>(root.get());
	QVERIFY(window);
	window->resize(1100, 800);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	auto* pane = findByTypePrefix(window->contentItem(), "SessionPane");
	QVERIFY(pane);
	QPointer<QQuickItem> send = findByTypePrefix(pane, "SendButton");
	QTRY_VERIFY(send && send->property("canSend").toBool());
	QPointer<QQuickItem> allow;
	QQuickItem* prose = nullptr;
	QTRY_VERIFY([&] {
		allow = findItem(pane, [](QQuickItem* item) { return item->isVisible() && item->property("iconName").toString() == u"check-all"; });
		prose = findItem(pane, [](QQuickItem* item) { return item->property("markdownSource").toString() == u"![picture](abc)"; });
		auto* doc = prose ? prose->findChild<MarkdownDocument*>() : nullptr;
		return allow && doc && !doc->previewsPending() && doc->imageActions().size() == 2;
	}());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, prose->mapToScene(QPointF(20, 25)).toPoint());
	QTRY_VERIFY(pane->property("lightboxShowing").toBool());
	const auto count = [&](const QString& op) {
		return std::ranges::count_if(f.fake.requests(), [&](const auto& req) { return req.value(u"op"_s).toString() == op; });
	};
	// Exercise the same signals emitted by Accessible.press, independently of pointer interception.
	QVERIFY(allow && QMetaObject::invokeMethod(allow, "clicked"));
	QVERIFY(send && QMetaObject::invokeMethod(send, "clicked"));
	QTest::qWait(150);
	QCOMPARE(count(u"permission_reply"_s), 0);
	QCOMPARE(count(u"prompt"_s), 0);
	QCOMPARE(composer->text(), u"draft"_s);
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!pane->property("lightboxOpen").toBool());
	QVERIFY(allow && QMetaObject::invokeMethod(allow, "clicked"));
	QTRY_COMPARE(count(u"permission_reply"_s), 1);
	QVERIFY(send && QMetaObject::invokeMethod(send, "clicked"));
	QTRY_COMPARE(count(u"prompt"_s), 1);
	QTRY_VERIFY(composer->text().isEmpty());
}

void TestMainWindow::markdownPreviewPreservesReadingDuringPaging()
{
	MainFixture f;
	const auto sid = u"ses_b"_s;
	const auto message = [](const QString& id, const QString& text) {
		const QJsonObject part{{u"type"_s, u"text"_s}, {u"text"_s, text}, {u"time"_s, 2}};
		return QJsonObject{{u"id"_s, id}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2},
		                   {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{part}}};
	};
	const QString markdown = u"![above](abc)\n\n"_s + u"Intro\n\n"_s.repeated(20) + u"Reading here\n\n![below](abc)\n\n"_s
	                         + u"Later\n\n"_s.repeated(60);
	f.stub.setPagedMessages(sid, {message(u"old"_s, u"Previous"_s), message(u"current"_s, markdown)}, 1, {});
	f.stub.deferImages = true;
	f.workspace->openSession(sid);
	QTRY_COMPARE(f.workspace->currentId(), sid);
	ChatSession* chat = f.workspace->current();
	QCOMPARE(chat->loadedStart(), 1);
	QJsonObject older;
	const auto answer = f.fake.onRequest;
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s) == u"messages"_s && request.contains(u"before"_s))
			older = request;
		else
			answer(request);
	};
	const auto restore = qScopeGuard([&] { f.fake.onRequest = answer; });
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> root(component.create());
	auto* window = qobject_cast<QQuickWindow*>(root.get());
	QVERIFY(window);
	window->resize(1000, 640);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	auto* view = findByTypePrefix(window->contentItem(), "ChatView");
	QVERIFY(view);
	QTRY_VERIFY(view->property("atYEnd").toBool() && !view->property("pendingJumpToEnd").toBool());
	QPointer<QQuickItem> prose = findItem(view, [](QQuickItem* item) {
		return item->property("markdownSource").toString().contains(u"Reading here");
	});
	QVERIFY(prose);
	QPointer<MarkdownDocument> doc = prose->findChild<MarkdownDocument*>();
	QVERIFY(doc && doc->previewsPending());
	const auto marker = [&]() -> qreal {
		const auto text = doc->document()->textDocument()->toPlainText();
		const int pos = static_cast<int>(text.indexOf(u"Reading here"));
		QRectF rect;
		QMetaObject::invokeMethod(prose, "positionToRectangle", Q_RETURN_ARG(QRectF, rect), Q_ARG(int, pos));
		return prose->mapToItem(view, rect.topLeft()).y();
	};
	view->setProperty("following", false);
	view->setProperty("contentY", view->property("contentY").toReal() + marker() + 2);
	chat->loadOlder();
	QTRY_VERIFY(!older.isEmpty() && chat->isLoadingOlder());
	QTRY_COMPARE(f.stub.imageRequests.size(), 1);
	const qreal before = marker();
	QVERIFY(std::abs(before + 2) < 1);
	const qreal height = prose->height();
	QImage image(120, 80, QImage::Format_RGB32);
	image.fill(Qt::blue);
	QBuffer buffer;
	QVERIFY(buffer.open(QIODevice::WriteOnly));
	QVERIFY(image.save(&buffer, "PNG"));
	f.stub.answerImage(f.stub.imageRequests.first(), QString::fromLatin1(buffer.data().toBase64()));
	QTRY_VERIFY(doc && !doc->previewsPending());
	QTRY_VERIFY(prose && prose->height() > height + 40);
	QVERIFY(chat->isLoadingOlder());
	QTRY_VERIFY(std::abs(marker() - before) < 1);
	answer(older);
	QTRY_COMPARE(chat->loadedStart(), 0);
	QTRY_VERIFY(!chat->isLoadingOlder());
	QCOMPARE(f.stub.imageRequests.size(), 1);
}

void TestMainWindow::markdownPreviewOpensLightbox()
{
	MainFixture f;
	QImage image(120, 80, QImage::Format_RGB32);
	image.fill(Qt::blue);
	QBuffer buffer;
	QVERIFY(buffer.open(QIODevice::WriteOnly));
	QVERIFY(image.save(&buffer, "PNG"));
	f.stub.imageData = QString::fromLatin1(buffer.data().toBase64());
	const auto reply = [](const QString& id) {
		const QString text = u"![first](abc) ![second](abc) [ordinary](abc)"_s;
		const QJsonObject part{{u"type"_s, u"text"_s}, {u"text"_s, text}, {u"time"_s, 2}};
		return QJsonObject{{u"id"_s, id}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2},
		                   {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{part}}};
	};
	const QJsonObject attachment{{u"type"_s, u"image"_s}, {u"id"_s, u"m1:0:0"_s}, {u"mime"_s, u"image/png"_s},
	                             {u"data"_s, QString()}, {u"size"_s, 1024}, {u"name"_s, u"attachment.png"_s}};
	const QJsonObject userMessage{{u"id"_s, u"m1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1}, {u"parts"_s, QJsonArray{attachment}}};
	f.stub.setMessages(u"ses_a"_s, {userMessage, reply(u"a:b"_s)});
	f.stub.setMessages(u"ses_b"_s, {});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	f.workspace->openSession(u"ses_a"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);

	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	auto* provider = new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	});
	engine.addImageProvider(u"chatimage"_s, provider);
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());
	QQuickItem* prose = nullptr;
	QTRY_VERIFY([&] {
		prose = findItem(window->contentItem(), [](QQuickItem* item) {
			return item->property("markdownSource").toString().startsWith(u"![first]");
		});
		auto* doc = prose ? prose->findChild<MarkdownDocument*>() : nullptr;
		return doc && !doc->previewsPending() && doc->imageActions().size() == 4;
	}());
	const auto images = f.workspace->current()->allImages();
	QCOMPARE(images.size(), 3);
	QVERIFY(images.at(1).toMap().value(u"token"_s) != images.last().toMap().value(u"token"_s));
	const auto requestsFor = [&](const QString& mid) {
		return std::ranges::count_if(f.fake.requests(), [&](const auto& req) {
			return req.value(u"image_id"_s).toString().startsWith(mid + u":m0:"_s);
		});
	};
	QTRY_COMPARE(requestsFor(u"a:b"_s), 1);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, prose->mapToScene(QPointF(20, 25)).toPoint());
	QQuickItem* box = nullptr;
	QTRY_VERIFY([&] {
		box = findByTypePrefix(window->contentItem(), "Lightbox");
		return box && box->property("shown").toBool();
	}());
	QCOMPARE(box->property("currentIndex").toInt(), 1);
	QTest::keyClick(window, Qt::Key_Right);
	QTRY_COMPARE(box->property("currentIndex").toInt(), 2);
	QTRY_VERIFY(box->property("captionText").toString().contains(u"second"));
	QTRY_VERIFY(findItem(box, [](QQuickItem* item) {
		return item->property("source").toUrl().scheme() == u"image" && item->property("status").toInt() == 1;
	}));
	QCOMPARE(requestsFor(u"a:b"_s), 1);
	QTest::keyClick(window, Qt::Key_Right);
	QTRY_COMPARE(box->property("currentIndex").toInt(), 0);
	QTRY_VERIFY(box->property("captionText").toString().contains(u"attachment.png"));
	QTest::keyClick(window, Qt::Key_Escape);
	// The foreground session is excluded from split view. Publish B's detach and a second free tile.
	f.stub.add(u"ses_c"_s, 3);
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->sessions()->count(), 3);
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s) && f.workspace->session(u"ses_b"_s)->previewsReady());
	QTRY_VERIFY(f.workspace->session(u"ses_c"_s) && f.workspace->session(u"ses_c"_s)->isReady());
	f.workspace->zoomTile(u"ses_c"_s);
	QTRY_COMPARE(f.workspace->zoomedId(), u"ses_c"_s);
	const QJsonObject event{{u"type"_s, u"message"_s}, {u"message"_s, reply(u"hidden"_s)}};
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_b"_s}, {u"event"_s, event}});
	QTRY_VERIFY(f.workspace->session(u"ses_b"_s)->blocks()->rowCount() > 0);
	provider->clearAll();
	emit f.workspace->clearImageCacheRequested();
	QTest::qWait(600);
	QCOMPARE(requestsFor(u"hidden"_s), 0);
}

void TestMainWindow::imageContextMenuKeepsOriginalBytes()
{
	MainFixture f;
	const auto makePngBytes = [](const QSize& size, Qt::GlobalColor color, const QString& origin) {
		QImage img(size, QImage::Format_RGB32);
		img.fill(color);
		img.setText(u"Origin"_s, origin);
		QBuffer buf;
		if(buf.open(QIODevice::WriteOnly))
		{
			img.save(&buf, "PNG");
		}
		return buf.data();
	};
	const QByteArray attBytes = makePngBytes(QSize(48, 32), Qt::red, u"stored-attachment-first"_s);
	const QByteArray secondAttBytes = makePngBytes(QSize(40, 24), Qt::green, u"stored-attachment-second"_s);
	const QByteArray previewBytes = makePngBytes(QSize(64, 40), Qt::blue, u"markdown-inline-preview"_s);
	QVERIFY(!attBytes.isEmpty() && !secondAttBytes.isEmpty() && !previewBytes.isEmpty());
	QVERIFY(attBytes != secondAttBytes && attBytes != previewBytes && secondAttBytes != previewBytes);
	const QString attB64 = QString::fromLatin1(attBytes.toBase64());
	const QString secondAttB64 = QString::fromLatin1(secondAttBytes.toBase64());
	const QString previewB64 = QString::fromLatin1(previewBytes.toBase64());

	const auto baseOnRequest = f.fake.onRequest;
	const auto restoreOnRequest = qScopeGuard([&] { f.fake.onRequest = baseOnRequest; });
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(request.value(u"op"_s).toString() == u"get_image"_s)
		{
			f.stub.imageRequests.append(request);
			const QString reqImageId = request.value(u"image_id"_s).toString();
			if(reqImageId == u"m1:0:0"_s)
			{
				f.stub.answerImage(request, attB64);
			}
			else if(reqImageId == u"m1:1:0"_s)
			{
				f.stub.answerImage(request, secondAttB64);
			}
			else
			{
				f.stub.answerImage(request, previewB64);
			}
			return;
		}
		baseOnRequest(request);
	};

	const QJsonObject firstAtt{{u"type"_s, u"image"_s}, {u"id"_s, u"m1:0:0"_s}, {u"mime"_s, u"image/png"_s},
	                           {u"data"_s, QString()}, {u"size"_s, static_cast<int>(attBytes.size())}, {u"name"_s, u"first.png"_s}};
	const QJsonObject secondAtt{{u"type"_s, u"image"_s}, {u"id"_s, u"m1:1:0"_s}, {u"mime"_s, u"image/png"_s},
	                            {u"data"_s, QString()}, {u"size"_s, static_cast<int>(secondAttBytes.size())}, {u"name"_s, u"second.png"_s}};
	const QJsonObject userMessage{{u"id"_s, u"m1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
	                              {u"parts"_s, QJsonArray{firstAtt, secondAtt}}};
	const QJsonObject previewPart{{u"type"_s, u"text"_s}, {u"text"_s, u"![preview](abc)"_s}, {u"time"_s, 2}};
	const QJsonObject replyMessage{{u"id"_s, u"a1"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2},
	                               {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{previewPart}}};
	f.stub.setMessages(u"ses_a"_s, {userMessage, replyMessage});
	f.stub.setMessages(u"ses_b"_s, {});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	f.workspace->openSession(u"ses_a"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);

	refgui::mermaid::MermaidService mermaidService;
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);
	auto* chatImages = new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& sid) {
		return ws ? ws->session(sid) : nullptr;
	});
	engine.addImageProvider(u"chatimage"_s, chatImages);
	ImageExport imageExport(*f.workspace, *chatImages, mermaidService);
	engine.rootContext()->setContextProperty(u"ImageExport"_s, &imageExport);
	wireImageEvictions(*f.workspace, *chatImages);
	const auto unwire = qScopeGuard([&] { QObject::disconnect(f.workspace.get(), nullptr, chatImages->cacheHost(), nullptr); });

	QSignalSpy saveReadySpy(&imageExport, &ImageExport::saveReady);
	QSignalSpy failedSpy(&imageExport, &ImageExport::failed);
	QSignalSpy finishedSpy(&imageExport, &ImageExport::finished);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 800);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	auto* pane = findByTypePrefix(window->contentItem(), "SessionPane");
	QVERIFY(pane);
	const auto findThumb = [&](const QString& imageId) {
		return findItem(pane, [&](QQuickItem* item) {
			return item->isVisible() && item->property("failureText").isValid()
			       && item->property("sessionId").toString() == u"ses_a"_s
			       && engine.toScriptValue(item->property("image")).property(u"id"_s).toString() == imageId;
		});
	};
	const auto findOpenMenu = [&]() -> QObject* {
		const QList<QObject*> menus = window->findChildren<QObject*>(u"imageActionsMenu"_s);
		for(QObject* candidate : menus)
		{
			if(candidate->property("opened").toBool())
			{
				return candidate;
			}
		}
		return nullptr;
	};
	const auto menuEntryTexts = [](QObject* menuObj) {
		QStringList labels;
		const QVariant rawEntries = menuObj->property("entries");
		const QVariantList entries = rawEntries.canConvert<QJSValue>()
		                                 ? rawEntries.value<QJSValue>().toVariant().toList()
		                                 : rawEntries.toList();
		for(const QVariant& entry : entries)
		{
			labels.append(entry.toMap().value(u"text"_s).toString());
		}
		return labels;
	};
	const auto lightboxExportSource = [](QQuickItem* box) {
		QVariant result;
		if(!QMetaObject::invokeMethod(box, "currentExportSource", Q_RETURN_ARG(QVariant, result)))
		{
			return QVariantMap{};
		}
		return result.canConvert<QJSValue>() ? result.value<QJSValue>().toVariant().toMap() : result.toMap();
	};
	const auto readAllFile = [](const QString& path) {
		QFile file(path);
		if(!file.open(QIODevice::ReadOnly))
		{
			return QByteArray{};
		}
		return file.readAll();
	};

	QQuickItem* thumb1 = nullptr;
	QQuickItem* prose = nullptr;
	QTRY_VERIFY([&] {
		thumb1 = findThumb(u"m1:0:0"_s);
		prose = findItem(pane, [](QQuickItem* item) {
			return item->property("markdownSource").toString() == u"![preview](abc)"_s;
		});
		auto* doc = prose ? prose->findChild<MarkdownDocument*>() : nullptr;
		return thumb1 && thumb1->property("ready").toBool() && thumb1->width() > 4.0 && thumb1->height() > 4.0
		       && doc && !doc->previewsPending() && doc->imageActions().size() == 2;
	}());
	QVERIFY(!pane->property("lightboxShowing").toBool());

	// 1. Right-click on stored attachment Thumbnail opens context menu without triggering left-click Lightbox; Copy works.
	const QPoint thumb1Center = thumb1->mapToScene(thumb1->boundingRect().center()).toPoint();
	QTest::mouseClick(window, Qt::RightButton, Qt::NoModifier, thumb1Center);
	QObject* openMenu = nullptr;
	QTRY_VERIFY((openMenu = findOpenMenu()) != nullptr);
	QCOMPARE(menuEntryTexts(openMenu), (QStringList{u"Copy image"_s, u"Save image as…"_s}));
	QVERIFY(!pane->property("lightboxShowing").toBool());
	auto* menuContent = openMenu->property("contentItem").value<QQuickItem*>();
	QVERIFY(menuContent);
	QQuickItem* copyEntry = findItem(menuContent, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickText")
		       && item->property("text").toString() == u"Copy image"_s;
	});
	QVERIFY(copyEntry);
	QTRY_VERIFY(copyEntry->width() > 0.0 && copyEntry->height() > 0.0);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                  copyEntry->mapToScene(copyEntry->boundingRect().center()).toPoint());
	QTRY_COMPARE(finishedSpy.count(), 1);
	QTRY_VERIFY(!openMenu->property("opened").toBool());
	QVERIFY(!pane->property("lightboxShowing").toBool());
	const QImage copiedThumb = QGuiApplication::clipboard()->image();
	QCOMPARE(copiedThumb.size(), QSize(48, 32));
	QCOMPARE(copiedThumb.pixelColor(10, 10), QColor(Qt::red));

	// 2. Right-click on inline Markdown preview opens context menu without triggering left-click Lightbox.
	const QPoint previewPt = prose->mapToScene(QPointF(20.0, 25.0)).toPoint();
	QTest::mouseClick(window, Qt::RightButton, Qt::NoModifier, previewPt);
	openMenu = nullptr;
	QTRY_VERIFY((openMenu = findOpenMenu()) != nullptr);
	QCOMPARE(menuEntryTexts(openMenu), (QStringList{u"Copy image"_s, u"Save image as…"_s}));
	QVERIFY(!pane->property("lightboxShowing").toBool());
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!openMenu->property("opened").toBool());
	QVERIFY(!pane->property("lightboxShowing").toBool());

	// 3. Open Lightbox on stored attachment and verify save validation, failure preservation, and byte-exact export.
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, thumb1Center);
	QQuickItem* lightbox = nullptr;
	QTRY_VERIFY([&] {
		lightbox = findByTypePrefix(pane, "Lightbox");
		return lightbox && lightbox->property("shown").toBool() && qFuzzyCompare(lightbox->opacity(), 1.0)
		       && lightbox->property("currentIndex").toInt() == 0 && !lightboxExportSource(lightbox).isEmpty();
	}());
	const QVariantMap storedSource = lightboxExportSource(lightbox);
	QCOMPARE(storedSource.value(u"id"_s).toString(), u"m1:0:0"_s);

	QTemporaryDir exportDir;
	QVERIFY(exportDir.isValid());

	// Reject non-local URL destination.
	imageExport.prepare(lightbox, storedSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 1);
	QCOMPARE(saveReadySpy.last().at(2).toStringList(), (QStringList{u"PNG image (*.png)"_s}));
	imageExport.save(lightbox, QUrl(u"https://example.com/out.png"_s), 0);
	QTRY_COMPARE(failedSpy.count(), 1);
	QCOMPARE(failedSpy.last().at(1).toString(), u"invalid_destination"_s);

	// Reject mismatched extension.
	imageExport.prepare(lightbox, storedSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 2);
	const QString wrongExtPath = exportDir.filePath(u"wrong.jpg"_s);
	imageExport.save(lightbox, QUrl::fromLocalFile(wrongExtPath), 0);
	QTRY_COMPARE(failedSpy.count(), 2);
	QCOMPARE(failedSpy.last().at(1).toString(), u"extension_mismatch"_s);
	QVERIFY(!QFileInfo::exists(wrongExtPath));

	// Write failure over an existing directory target leaves its sentinel file intact.
	QVERIFY(QDir(exportDir.path()).mkdir(u"keep_dir.png"_s));
	const QString sentinelPath = exportDir.filePath(u"keep_dir.png/sentinel.txt"_s);
	{
		QFile sentinelFile(sentinelPath);
		QVERIFY(sentinelFile.open(QIODevice::WriteOnly));
		QCOMPARE(sentinelFile.write("keep-dir-sentinel"), qint64(17));
	}
	imageExport.prepare(lightbox, storedSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 3);
	imageExport.save(lightbox, QUrl::fromLocalFile(exportDir.filePath(u"keep_dir.png"_s)), 0);
	QTRY_COMPARE(failedSpy.count(), 3);
	QCOMPARE(failedSpy.last().at(1).toString(), u"write_failed"_s);
	QCOMPARE(readAllFile(sentinelPath), QByteArrayLiteral("keep-dir-sentinel"));

	// Appending a missing extension must re-prompt instead of silently overwriting an existing file.
	const QString existingPngPath = exportDir.filePath(u"existing.png"_s);
	{
		QFile existingFile(existingPngPath);
		QVERIFY(existingFile.open(QIODevice::WriteOnly));
		QCOMPARE(existingFile.write("original-disk-file"), qint64(18));
	}
	imageExport.prepare(lightbox, storedSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 4);
	imageExport.save(lightbox, QUrl::fromLocalFile(exportDir.filePath(u"existing"_s)), 0);
	QTRY_COMPARE(saveReadySpy.count(), 5);
	QCOMPARE(saveReadySpy.last().at(1).toUrl(), QUrl::fromLocalFile(existingPngPath));
	QCOMPARE(readAllFile(existingPngPath), QByteArrayLiteral("original-disk-file"));
	imageExport.cancel(lightbox);

	// Valid save writes the exact original PNG bytes without re-encoding.
	imageExport.prepare(lightbox, storedSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 6);
	const QString savedAttPath = exportDir.filePath(u"stored_out.png"_s);
	QTRY_VERIFY(lightbox->hasActiveFocus());
	imageExport.save(lightbox, QUrl::fromLocalFile(savedAttPath), 0);
	QTRY_COMPARE(finishedSpy.count(), 2);
	QCOMPARE(readAllFile(savedAttPath), attBytes);

	// 4. Navigate Lightbox to inline Markdown preview and verify byte-exact export.
	QTest::keyClick(window, Qt::Key_Right);
	QTRY_COMPARE(lightbox->property("currentIndex").toInt(), 1);
	QTest::keyClick(window, Qt::Key_Right);
	QVariantMap previewSource;
	QTRY_VERIFY([&] {
		if(lightbox->property("currentIndex").toInt() != 2)
		{
			return false;
		}
		previewSource = lightboxExportSource(lightbox);
		return !previewSource.isEmpty() && previewSource.value(u"preview"_s).toBool();
	}());
	imageExport.prepare(lightbox, previewSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 7);
	const QString savedPreviewPath = exportDir.filePath(u"preview_out.png"_s);
	imageExport.save(lightbox, QUrl::fromLocalFile(savedPreviewPath), 0);
	QTRY_COMPARE(finishedSpy.count(), 3);
	QCOMPARE(readAllFile(savedPreviewPath), previewBytes);

	// 5. Revocation on Lightbox navigation prevents cross-image mixup.
	imageExport.prepare(lightbox, previewSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 8);
	QTest::keyClick(window, Qt::Key_Left);
	QTRY_COMPARE(lightbox->property("currentIndex").toInt(), 1);
	const QString staleNavPath = exportDir.filePath(u"stale_nav.png"_s);
	imageExport.save(lightbox, QUrl::fromLocalFile(staleNavPath), 0);
	QTRY_COMPARE(failedSpy.count(), 4);
	QCOMPARE(failedSpy.last().at(1).toString(), u"expired"_s);
	QVERIFY(!QFileInfo::exists(staleNavPath));

	// 6. Full cache clear revokes an in-progress save before write.
	QVariantMap secondSource;
	QTRY_VERIFY([&] {
		secondSource = lightboxExportSource(lightbox);
		return secondSource.value(u"id"_s).toString() == u"m1:1:0"_s;
	}());
	imageExport.prepare(lightbox, secondSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 9);
	emit f.workspace->clearImageCacheRequested();
	const QString staleCachePath = exportDir.filePath(u"stale_cache.png"_s);
	imageExport.save(lightbox, QUrl::fromLocalFile(staleCachePath), 0);
	QTRY_COMPARE(failedSpy.count(), 5);
	QCOMPARE(failedSpy.last().at(1).toString(), u"expired"_s);
	QVERIFY(!QFileInfo::exists(staleCachePath));

	const auto freshSecondSource = [&] {
		QVariantMap src = secondSource;
		src.insert(u"cacheGeneration"_s, f.workspace->imageCacheGeneration());
		return src;
	};

	// 7. Cache clear right after save() while the worker task is queued aborts before opening QSaveFile.
	imageExport.prepare(lightbox, freshSecondSource(), true);
	QTRY_COMPARE(saveReadySpy.count(), 10);
	const QString revokedQueuedPath = exportDir.filePath(u"revoked_queued.png"_s);
	{
		QSemaphore workerEntered;
		QSemaphore releaseWorker;
		const auto releaseGuard = qScopeGuard([&] {
			releaseWorker.release();
			imageExport.m_worker.waitForDone();
		});
		imageExport.m_worker.start([&workerEntered, &releaseWorker] {
			workerEntered.release();
			static_cast<void>(releaseWorker.tryAcquire(1, 5000));
		});
		QVERIFY(workerEntered.tryAcquire(1, 5000));
		imageExport.save(lightbox, QUrl::fromLocalFile(revokedQueuedPath), 0);
		emit f.workspace->clearImageCacheRequested();
	}
	QCoreApplication::processEvents();
	QCOMPARE(failedSpy.count(), 6);
	QCOMPARE(failedSpy.last().at(1).toString(), u"expired"_s);
	QCOMPARE(finishedSpy.count(), 3);
	QVERIFY(!QFileInfo::exists(revokedQueuedPath));

	// 8. Cache clear after QSaveFile::write() and before commit() cancels writing and preserves the existing file.
	const QString revokedOverwritePath = exportDir.filePath(u"revoked_overwrite.png"_s);
	{
		QFile existingTarget(revokedOverwritePath);
		QVERIFY(existingTarget.open(QIODevice::WriteOnly));
		QCOMPARE(existingTarget.write("keep-before-commit"), static_cast<qint64>(18));
	}
	imageExport.prepare(lightbox, freshSecondSource(), true);
	QTRY_COMPARE(saveReadySpy.count(), 11);
	{
		QSemaphore beforeCommitEntered;
		QSemaphore releaseBeforeCommit;
		const auto cleanupHook = qScopeGuard([&] {
			imageExport.m_beforeCommitForTest = {};
			releaseBeforeCommit.release();
			imageExport.m_worker.waitForDone();
		});
		imageExport.m_beforeCommitForTest = [&beforeCommitEntered, &releaseBeforeCommit] {
			beforeCommitEntered.release();
			static_cast<void>(releaseBeforeCommit.tryAcquire(1, 5000));
		};
		imageExport.save(lightbox, QUrl::fromLocalFile(revokedOverwritePath), 0);
		QVERIFY(beforeCommitEntered.tryAcquire(1, 5000));
		emit f.workspace->clearImageCacheRequested();
	}
	QCoreApplication::processEvents();
	QCOMPARE(failedSpy.count(), 7);
	QCOMPARE(failedSpy.last().at(1).toString(), u"expired"_s);
	QCOMPARE(finishedSpy.count(), 3);
	QCOMPARE(readAllFile(revokedOverwritePath), QByteArrayLiteral("keep-before-commit"));

	// 9. Explicit cancel() right after save() aborts before disk write without emitting failed or finished.
	imageExport.prepare(lightbox, freshSecondSource(), true);
	QTRY_COMPARE(saveReadySpy.count(), 12);
	const QString cancelledQueuedPath = exportDir.filePath(u"cancelled_queued.png"_s);
	{
		QSemaphore workerEntered;
		QSemaphore releaseWorker;
		const auto releaseGuard = qScopeGuard([&] {
			releaseWorker.release();
			imageExport.m_worker.waitForDone();
		});
		imageExport.m_worker.start([&workerEntered, &releaseWorker] {
			workerEntered.release();
			static_cast<void>(releaseWorker.tryAcquire(1, 5000));
		});
		QVERIFY(workerEntered.tryAcquire(1, 5000));
		imageExport.save(lightbox, QUrl::fromLocalFile(cancelledQueuedPath), 0);
		imageExport.cancel(lightbox);
	}
	QCoreApplication::processEvents();
	QCOMPARE(failedSpy.count(), 7);
	QCOMPARE(finishedSpy.count(), 3);
	QVERIFY(!QFileInfo::exists(cancelledQueuedPath));

	// 10. Owner destruction right after save() aborts before disk write without emitting failed or finished.
	const QString ownerDestroyedPath = exportDir.filePath(u"owner_destroyed.png"_s);
	{
		auto tempOwner = std::make_unique<QQuickItem>();
		const QVariantMap localSource{{u"sourceUrl"_s, u"data:image/png;base64,"_s + attB64},
		                              {u"name"_s, u"local.png"_s}};
		imageExport.prepare(tempOwner.get(), localSource, true);
		QTRY_COMPARE(saveReadySpy.count(), 13);
		QSemaphore workerEntered;
		QSemaphore releaseWorker;
		const auto releaseGuard = qScopeGuard([&] {
			releaseWorker.release();
			imageExport.m_worker.waitForDone();
		});
		imageExport.m_worker.start([&workerEntered, &releaseWorker] {
			workerEntered.release();
			static_cast<void>(releaseWorker.tryAcquire(1, 5000));
		});
		QVERIFY(workerEntered.tryAcquire(1, 5000));
		imageExport.save(tempOwner.get(), QUrl::fromLocalFile(ownerDestroyedPath), 0);
		tempOwner.reset();
	}
	QCoreApplication::processEvents();
	QCOMPARE(failedSpy.count(), 7);
	QCOMPARE(finishedSpy.count(), 3);
	QVERIFY(!QFileInfo::exists(ownerDestroyedPath));

	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!lightbox->property("shown").toBool());
	QVERIFY2(warningSpy.isEmpty(), "Image context menu and export emitted QML warnings");
}

void TestMainWindow::attachmentFailureNeedsRejection_data()
{
	QTest::addColumn<QString>("mode");
	QTest::addColumn<QJsonValue>("ok");
	QTest::addColumn<QString>("code");
	QTest::addColumn<QString>("expected");

	const QString missing = u"attachment_missing"_s;
	const QString damaged = u"attachment_damaged"_s;
	const QString generic = u"attachment_unavailable"_s;
	const QString reply = u"reply"_s;
	QTest::newRow("missing") << reply << QJsonValue(false) << missing << missing;
	QTest::newRow("missing-no-ok") << reply << QJsonValue(QJsonValue::Undefined) << missing << generic;
	QTest::newRow("missing-null-ok") << reply << QJsonValue(QJsonValue::Null) << missing << generic;
	QTest::newRow("damaged") << reply << QJsonValue(false) << damaged << damaged;
	QTest::newRow("damaged-no-ok") << reply << QJsonValue(QJsonValue::Undefined) << damaged << generic;
	QTest::newRow("damaged-null-ok") << reply << QJsonValue(QJsonValue::Null) << damaged << generic;
	QTest::newRow("non-boolean") << reply << QJsonValue(u"false"_s) << damaged << generic;
	QTest::newRow("missing-mixed") << u"mixed"_s << QJsonValue(false) << missing << generic;
	QTest::newRow("damaged-mixed") << u"mixed"_s << QJsonValue(false) << damaged << generic;
	QTest::newRow("unknown-code") << reply << QJsonValue(false) << u"read_only"_s << generic;
	QTest::newRow("message-only") << u"message"_s << QJsonValue(false) << missing << generic;
	QTest::newRow("invalid-base64") << u"base64"_s << QJsonValue(true) << QString() << generic;
	QTest::newRow("invalid-image") << u"decode"_s << QJsonValue(true) << QString() << generic;
	QTest::newRow("disconnected") << u"disconnect"_s << QJsonValue() << QString() << generic;
}

void TestMainWindow::attachmentFailureNeedsRejection()
{
	QFETCH(QString, mode);
	QFETCH(QJsonValue, ok);
	QFETCH(QString, code);
	QFETCH(QString, expected);
	MainFixture f;
	f.stub.deferImages = true;
	ChatImageProvider provider([ws = QPointer<Workspace>(f.workspace.get())](const QString& sid) {
		return ws ? ws->session(sid) : nullptr;
	});
	wireImageEvictions(*f.workspace, provider);
	const auto unwire = qScopeGuard([&] { QObject::disconnect(f.workspace.get(), nullptr, provider.cacheHost(), nullptr); });
	const auto& calls = f.stub.imageRequests;
	const QString sid = f.workspace->currentId();
	const QString id = u"user:photos:1:0"_s;
	QSignalSpy results(f.workspace->current(), &ChatSession::attachmentResult);
	ImageTicket ticket(provider, sid, id);
	QTRY_COMPARE(calls.size(), 1);
	const QJsonObject request = calls.first();
	QCOMPARE(request.value(u"session_id"_s).toString(), sid);
	QCOMPARE(request.value(u"image_id"_s).toString(), id);
	if(mode == u"reply" || mode == u"mixed")
	{
		QJsonValue result = QJsonValue::Null;
		if(mode == u"mixed")
		{
			const QString png = solidPng(QSize(24, 16), Qt::green);
			QVERIFY(!png.isEmpty());
			const QJsonObject image{{u"mime"_s, u"image/png"_s}, {u"data"_s, png}, {u"id"_s, id}};
			result = QJsonObject{{u"image"_s, image}};
		}
		sendImageFailure(f.fake, request, ok, code, result);
		QVERIFY(imageRepliesDelivered(f));
		QCOMPARE(results.size(), 1);
	}
	else if(mode == u"message")
	{
		f.fake.fail(request, code);
	}
	else if(mode == u"disconnect")
	{
		f.fake.socket()->close();
	}
	else
	{
		f.stub.answerImage(request, mode == u"base64" ? u"!"_s : u"bm90LWFuLWltYWdl"_s);
	}
	QTRY_COMPARE(ticket.done.size(), 1);
	QVERIFY(!ticket.response->errorString().isEmpty());
	if(mode == u"disconnect")
	{
		QVERIFY(ticket.response->errorString() != u"attachment_missing" && ticket.response->errorString() != u"attachment_damaged");
		QVERIFY(results.size() <= 1);
	}
	else
	{
		QCOMPARE(ticket.response->errorString(), expected);
		QCOMPARE(results.size(), 1);
	}
	if(!results.isEmpty())
	{
		QCOMPARE(results.first().at(0).toString(), id);
		QCOMPARE(results.first().at(1).toString(), expected);
	}
	QCOMPARE(calls.size(), 1);
}

void TestMainWindow::attachmentEvictionInvalidatesOldFlight_data()
{
	QTest::addColumn<QString>("event");
	QTest::newRow("removed-message") << u"message"_s;
	QTest::newRow("trim") << u"trim"_s;
	QTest::newRow("dropped-session") << u"session"_s;
	QTest::newRow("reconnected") << u"disconnect"_s;
}

void TestMainWindow::attachmentEvictionInvalidatesOldFlight()
{
	QFETCH(QString, event);
	MainFixture f;
	f.stub.deferImages = true;
	const QString sid = u"ses_b"_s;
	const QString mid = u"user:photos"_s;
	const QString first = mid + u":0:0"_s;
	const QString second = mid + u":1:0"_s;
	const auto image = [](const QString& id) {
		return QJsonObject{{u"type"_s, u"image"_s}, {u"id"_s, id}, {u"mime"_s, u"image/png"_s}, {u"data"_s, QString()}};
	};
	const QJsonObject message{{u"id"_s, mid}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
	                          {u"parts"_s, QJsonArray{image(first), image(second)}}};
	const QString otherMid = u"user:other"_s;
	const QString otherSid = event == u"session" ? u"ses_a"_s : sid;
	const QString otherId = event == u"session" ? first : otherMid + u":0:0"_s;
	QStringList expectedImages{first, second};
	if(event == u"trim")
	{
		f.workspace->settings()->setMessageWindowSize(10);
		QJsonArray all;
		for(int seq = 0; seq < 40; ++seq)
		{
			if(seq == 34)
			{
				all.append(message);
				continue;
			}
			const QString id = seq == 24 ? otherMid : u"m_%1"_s.arg(seq);
			const QJsonObject text{{u"type"_s, u"text"_s}, {u"text"_s, id}};
			all.append(QJsonObject{{u"id"_s, id}, {u"role"_s, u"user"_s}, {u"time"_s, seq + 1},
			                       {u"parts"_s, QJsonArray{seq == 24 ? image(otherId) : text}}});
		}
		f.stub.setPagedMessages(sid, all, 20, {});
		expectedImages.prepend(otherId);
	}
	else
	{
		f.stub.setMessages(sid, {message});
	}
	const auto galleryIds = [](const ChatSession* chat) {
		QStringList ids;
		for(const auto& item : chat->allImages())
		{
			ids.append(item.toMap().value(u"id"_s).toString());
		}
		return ids;
	};
	f.workspace->openSession(sid);
	QTRY_COMPARE(f.workspace->currentId(), sid);
	const QPointer<ChatSession> old = f.workspace->current();
	QVERIFY(old);
	QCOMPARE(galleryIds(old), expectedImages);

	ChatImageProvider provider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	});
	wireImageEvictions(*f.workspace, provider);
	const auto unwire = qScopeGuard([&] { QObject::disconnect(f.workspace.get(), nullptr, provider.cacheHost(), nullptr); });
	const auto& calls = f.stub.imageRequests;
	const QString png = solidPng(QSize(24, 16), Qt::green);
	QVERIFY(!png.isEmpty());

	// An unrelated message or the same image in another session must survive targeted eviction.
	ImageTicket other(provider, otherSid, otherId);
	QTRY_COMPARE(calls.size(), 1);
	QCOMPARE(calls.last().value(u"session_id"_s).toString(), otherSid);
	QCOMPARE(calls.last().value(u"image_id"_s).toString(), otherId);
	f.stub.answerImage(calls.last(), png);
	QTRY_COMPARE(other.done.size(), 1);
	QVERIFY(other.response->errorString().isEmpty());
	ImageTicket warm(provider, sid, first);
	QTRY_COMPARE(calls.size(), 2);
	QCOMPARE(calls.last().value(u"session_id"_s).toString(), sid);
	QCOMPARE(calls.last().value(u"image_id"_s).toString(), first);
	f.stub.answerImage(calls.last(), png);
	QTRY_COMPARE(warm.done.size(), 1);
	QVERIFY(warm.response->errorString().isEmpty());
	ImageTicket pending(provider, sid, second);
	QTRY_COMPARE(calls.size(), 3);
	const QJsonObject previous = calls.last();
	QCOMPARE(previous.value(u"session_id"_s).toString(), sid);
	QCOMPARE(previous.value(u"image_id"_s).toString(), second);
	emit old->previewPartsEvicted({mid + u":m0"_s});
	emit f.workspace->clearPreviewsRequested(sid);
	ImageTicket retained(provider, sid, first);
	QTRY_COMPARE(retained.done.size(), 1);
	QVERIFY(retained.response->errorString().isEmpty() && pending.done.isEmpty());
	QCOMPARE(calls.size(), 3);

	QSignalSpy priorResults(old, &ChatSession::attachmentResult);
	if(event == u"message")
	{
		QSignalSpy evicted(f.workspace.get(), &Workspace::sessionMessagesEvicted);
		const QJsonObject removed{{u"type"_s, u"removed"_s}, {u"message_id"_s, mid}};
		f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, sid}, {u"event"_s, removed}});
		QTRY_COMPARE(evicted.size(), 1);
		QCOMPARE(evicted.first().at(0).toString(), sid);
		QCOMPARE(evicted.first().at(1).toStringList(), QStringList{mid});
		QVERIFY(old && old->allImages().isEmpty());
		const QJsonObject restored{{u"type"_s, u"message"_s}, {u"message"_s, message}};
		f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, sid}, {u"event"_s, restored}});
	}
	else if(event == u"trim")
	{
		QSignalSpy evicted(f.workspace.get(), &Workspace::sessionMessagesEvicted);
		QCOMPARE(old->loadedStart(), 20);
		QCOMPARE(old->loadedEnd(), 40);
		old->loadOlder();
		QTRY_VERIFY(old && old->loadedStart() == 10 && old->loadedEnd() == 30 && !old->isLoadingOlder());
		QCOMPARE(evicted.size(), 1);
		QCOMPARE(evicted.first().at(0).toString(), sid);
		const QStringList ids = evicted.first().at(1).toStringList();
		QVERIFY(ids.contains(mid) && !ids.contains(otherMid));
		QCOMPARE(galleryIds(old), QStringList{otherId});
		QTRY_COMPARE(pending.done.size(), 1);
		QVERIFY(!pending.response->errorString().isEmpty());
		QVERIFY(old && old->hasNewer());
		old->loadNewer();
		QTRY_VERIFY(old && old->loadedStart() == 20 && old->loadedEnd() == 40 && !old->isLoadingNewer());
		QCOMPARE(f.workspace->current(), old.data());
		QCOMPARE(evicted.size(), 2);
		QCOMPARE(evicted.last().at(0).toString(), sid);
		QVERIFY(!evicted.last().at(1).toStringList().contains(otherMid));
	}
	else if(event == u"session")
	{
		QSignalSpy dropped(f.workspace.get(), &Workspace::sessionDropped);
		f.stub.setSession(sid, sessionInfoJson(sid, {.live = false}));
		f.stub.broadcastSessions();
		QTRY_COMPARE(dropped.size(), 1);
		QVERIFY(!f.workspace->session(sid));
		f.stub.add(sid, 2);
		f.stub.broadcastSessions();
		f.workspace->openSession(sid);
	}
	else
	{
		QSignalSpy cleared(f.workspace.get(), &Workspace::clearImageCacheRequested);
		QSignalSpy accepted(&f.fake, &FakeBackend::accepted);
		f.fake.socket()->close();
		QTRY_VERIFY(!cleared.isEmpty());
		QTRY_VERIFY(!accepted.isEmpty());
	}
	QTRY_COMPARE(pending.done.size(), 1);
	QVERIFY(!pending.response->errorString().isEmpty());
	QTRY_COMPARE(f.workspace->currentId(), sid);
	const QPointer<ChatSession> current = f.workspace->session(sid);
	QTRY_VERIFY(current && current->previewsReady() && galleryIds(current) == expectedImages);
	if(event == u"session")
	{
		QVERIFY(current != old);
	}
	if(event != u"disconnect")
	{
		QVERIFY(priorResults.isEmpty());
		ImageTicket unrelated(provider, otherSid, otherId);
		QTRY_COMPARE(unrelated.done.size(), 1);
		QVERIFY(unrelated.response->errorString().isEmpty());
		QCOMPARE(calls.size(), 3);
	}
	else
	{
		QVERIFY(priorResults.size() <= 1);
		if(!priorResults.isEmpty())
		{
			QCOMPARE(priorResults.first().at(1).toString(), u"attachment_unavailable"_s);
		}
	}

	QSignalSpy freshResults(current, &ChatSession::attachmentResult);
	ImageTicket reload(provider, sid, first);
	QTRY_COMPARE(calls.size(), 4);
	QCOMPARE(calls.last().value(u"session_id"_s).toString(), sid);
	QCOMPARE(calls.last().value(u"image_id"_s).toString(), first);
	f.stub.answerImage(calls.last(), png);
	QTRY_COMPARE(reload.done.size(), 1);
	QVERIFY(reload.response->errorString().isEmpty());
	QCOMPARE(freshResults.size(), 1);
	QCOMPARE(freshResults.first().at(0).toString(), first);
	QVERIFY(freshResults.first().at(1).toString().isEmpty());
	if(event == u"message" || event == u"trim")
	{
		// A stale success must not seed the cache before the next request.
		f.stub.answerImage(previous, png);
		QVERIFY(imageRepliesDelivered(f));
		QCOMPARE(freshResults.size(), 1);
	}
	ImageTicket fresh(provider, sid, second);
	QTRY_COMPARE(calls.size(), 5);
	const QJsonObject replacement = calls.last();
	QCOMPARE(replacement.value(u"session_id"_s).toString(), sid);
	QCOMPARE(replacement.value(u"image_id"_s).toString(), second);
	if(event == u"session")
	{
		f.fake.fail(previous, u"stale"_s, u"attachment_damaged"_s);
		QVERIFY(imageRepliesDelivered(f));
		QVERIFY(fresh.done.isEmpty());
		QCOMPARE(freshResults.size(), 1);
	}
	f.stub.answerImage(replacement, png);
	QTRY_COMPARE(fresh.done.size(), 1);
	QVERIFY(fresh.response->errorString().isEmpty());
	QCOMPARE(freshResults.size(), 2);
	QCOMPARE(freshResults.last().at(0).toString(), second);
	QVERIFY(freshResults.last().at(1).toString().isEmpty());
	QCOMPARE(pending.done.size(), 1);
	QCOMPARE(calls.size(), 5);
}

void TestMainWindow::missingAttachmentKeepsOtherImages()
{
	MainFixture f;
	f.stub.deferImages = true;
	const QString a = u"ses_a"_s;
	const QString b = u"ses_b"_s;
	const QString mid = u"user:photos"_s;
	const QString first = mid + u":1:0"_s;
	const QString second = mid + u":2:0"_s;
	const QString text = u"Compare [Image 1] and [Image 2]"_s;
	const auto image = [](const QString& id, const QString& name) {
		return QJsonObject{{u"type"_s, u"image"_s}, {u"id"_s, id}, {u"mime"_s, u"image/png"_s},
		                   {u"data"_s, QString()}, {u"size"_s, 1024}, {u"name"_s, name}};
	};
	const QJsonObject one = image(first, u"first.png"_s);
	const QJsonObject two = image(second, u"second.png"_s);
	const QJsonObject prompt{{u"type"_s, u"text"_s}, {u"text"_s, text}};
	f.stub.setMessages(a, {QJsonObject{{u"id"_s, mid}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
	                                  {u"parts"_s, QJsonArray{prompt, one, two}}}});
	f.stub.setMessages(b, {});
	f.workspace->openSession(b);
	QTRY_COMPARE(f.workspace->currentId(), b);
	f.workspace->openSession(a);
	QTRY_COMPARE(f.workspace->currentId(), a);
	const auto gallery = f.workspace->current()->allImages();
	QCOMPARE(gallery.size(), 2);
	QCOMPARE(gallery.first().toMap().value(u"id"_s).toString(), first);
	QCOMPARE(gallery.last().toMap().value(u"id"_s).toString(), second);

	const QString png = solidPng(QSize(120, 80), Qt::blue);
	const QSize sizeB(24, 16);
	const QString pngB = solidPng(sizeB, Qt::green);
	QVERIFY(!png.isEmpty() && !pngB.isEmpty());
	QQmlEngine engine;
	QSignalSpy warnings(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	auto* provider = new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	});
	engine.addImageProvider(u"chatimage"_s, provider);
	wireImageEvictions(*f.workspace, *provider);
	const auto unwire = qScopeGuard([&] { QObject::disconnect(f.workspace.get(), nullptr, provider->cacheHost(), nullptr); });
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window && QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto& calls = f.stub.imageRequests;
	QTRY_COMPARE(calls.size(), 2);
	const int broken = calls.first().value(u"image_id"_s).toString() == first ? 0 : 1;
	QCOMPARE(calls.at(broken).value(u"image_id"_s).toString(), first);
	QCOMPARE(calls.at(1 - broken).value(u"image_id"_s).toString(), second);
	f.fake.fail(calls.at(broken), u"failed"_s, u"attachment_missing"_s);
	f.stub.answerImage(calls.at(1 - broken), png);
	const auto thumb = [&](const QString& sid, const QString& id) {
		return findItem(window->contentItem(), [&](QQuickItem* item) {
			return item->isVisible() && item->property("failureText").isValid() && item->property("sessionId").toString() == sid
			       && engine.toScriptValue(item->property("image")).property(u"id"_s).toString() == id;
		});
	};
	QTRY_VERIFY(thumb(a, first) && thumb(a, second));
	QPointer<QQuickItem> failed = thumb(a, first);
	QPointer<QQuickItem> other = thumb(a, second);
	QTRY_VERIFY(failed && failed->property("failed").toBool() && other && other->property("ready").toBool());
	const auto shows = [&](const QString& label) {
		return findItem(failed, [&](auto* item) { return item->isVisible() && item->property("text").toString() == label; });
	};
	QVERIFY(shows(u"Image missing"_s));
	const auto click = [&](QQuickItem* item) {
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, item->mapToScene(item->boundingRect().center()).toPoint());
	};
	qsizetype expected = 2;
	const auto requestedFirst = [&](const QString& sid) {
		return calls.size() == expected && calls.last().value(u"session_id"_s).toString() == sid
		       && calls.last().value(u"image_id"_s).toString() == first;
	};
	click(failed);
	++expected;
	QTRY_VERIFY(requestedFirst(a));
	f.fake.fail(calls.last(), u"failed"_s, u"attachment_missing"_s);
	auto* box = findByTypePrefix(window->contentItem(), "Lightbox");
	QVERIFY(box);
	auto* retry = findItem(box, [](auto* item) { return item->objectName() == u"lightboxRetryButton"_s; });
	QVERIFY(retry);
	QTRY_VERIFY(retry->isVisible() && retry->property("text").toString() == u"Attachment not found · Retry");
	QTRY_VERIFY(qFuzzyCompare(box->opacity(), 1.0));
	QVERIFY(box->property("captionText").toString().startsWith(u"1 / 2"));
	click(retry);
	++expected;
	QTRY_VERIFY(requestedFirst(a));
	f.fake.fail(calls.last(), u"failed"_s, u"attachment_damaged"_s);
	QTRY_VERIFY(shows(u"Image damaged"_s));
	QTRY_VERIFY(retry->isVisible() && retry->property("text").toString() == u"Image damaged · Retry");

	// Switching pictures clears the reason, and the other picture is already cached.
	const auto readyInBox = [&](const QString& id) {
		return findItem(box, [&](auto* item) {
			return item->property("source").toUrl().toString().endsWith(id) && item->property("status").toInt() == 1;
		});
	};
	QTest::keyClick(window, Qt::Key_Right);
	QTRY_VERIFY(readyInBox(second));
	QVERIFY(!retry->isVisible());
	QCOMPARE(calls.size(), expected);
	QTest::keyClick(window, Qt::Key_Left);
	++expected;
	QTRY_VERIFY(requestedFirst(a));
	// Neither an untrusted error message nor a local decode failure is evidence of damage.
	f.fake.fail(calls.last(), u"attachment_missing"_s, u"read_only"_s);
	QTRY_VERIFY(shows(u"Image unavailable"_s));
	QTRY_COMPARE(retry->property("text").toString(), u"Image unavailable · Retry"_s);
	click(retry);
	++expected;
	QTRY_VERIFY(requestedFirst(a));
	f.stub.answerImage(calls.last(), u"bm90LWFuLWltYWdl"_s);
	QTRY_VERIFY(retry->isVisible());
	QVERIFY(shows(u"Image unavailable"_s));

	for(const auto ok : {QJsonValue::Undefined, QJsonValue::Null})
	{
		click(retry);
		++expected;
		QTRY_VERIFY(requestedFirst(a));
		QVERIFY(!retry->isVisible());
		sendImageFailure(f.fake, calls.last(), ok, ok == QJsonValue::Undefined ? u"attachment_missing"_s : u"attachment_damaged"_s);
		QTRY_VERIFY(retry->isVisible() && retry->property("text").toString() == u"Image unavailable · Retry");
		QVERIFY(shows(u"Image unavailable"_s));
		QVERIFY(!findItem(window->contentItem(), [](auto* item) {
			return item->isVisible() && item->property("text").toString().contains(u"private image error");
		}));
		QCOMPARE(calls.size(), expected);
	}

	// Keep one stale RPC for each arrival order: damage before B, success and damage after B.
	std::deque<ImageTicket> obsolete;
	QJsonObject beforeB, successAfterB, damageAfterB;
	for(auto* request : {&beforeB, &successAfterB, &damageAfterB})
	{
		auto& ticket = obsolete.emplace_back(*provider, a, first);
		++expected;
		QTRY_VERIFY(requestedFirst(a));
		*request = calls.last();
		emit f.workspace->sessionMessagesEvicted(a, {mid});
		QTRY_COMPARE(ticket.done.size(), 1);
		QVERIFY(!ticket.response->errorString().isEmpty());
	}
	click(retry);
	++expected;
	QTRY_VERIFY(requestedFirst(a));
	f.stub.answerImage(calls.last(), png);
	QTRY_VERIFY(readyInBox(first) && failed && failed->property("ready").toBool());
	QVERIFY(!retry->isVisible() && !failed->property("failed").toBool());
	QVERIFY(other && other->property("ready").toBool());
	QCOMPARE(calls.size(), expected); // thumbnail recovery did not request a second copy
	QCOMPARE(f.workspace->current()->allImages(), gallery);
	QVERIFY(findItem(window->contentItem(), [&](auto* item) { return item->property("content").toString() == text; }));

	const QPointer<ChatSession> sessionA = f.workspace->current();
	QSignalSpy late(sessionA, &ChatSession::attachmentResult);
	const QPointer<QQuickItem> closing(box);
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!closing || !closing->isVisible());

	// This last A flight is detached, not evicted, by the switch.
	emit f.workspace->sessionMessagesEvicted(a, {mid});
	ImageTicket detached(*provider, a, first);
	++expected;
	QTRY_VERIFY(requestedFirst(a));
	const QJsonObject activeA = calls.last();
	const QJsonObject textB{{u"type"_s, u"text"_s}, {u"text"_s, u"Look at [Image 1]"_s}};
	f.stub.setMessages(b, {QJsonObject{{u"id"_s, mid}, {u"role"_s, u"user"_s}, {u"time"_s, 2},
	                                  {u"parts"_s, QJsonArray{textB, one}}}});
	QSignalSpy oldFirstSession(failed.data(), SIGNAL(sessionIdChanged()));
	QSignalSpy oldSecondSession(other.data(), SIGNAL(sessionIdChanged()));
	QVERIFY(oldFirstSession.isValid() && oldSecondSession.isValid());
	f.workspace->openSession(b);
	QTRY_COMPARE(f.workspace->currentId(), b);
	const QPointer<ChatSession> sessionB = f.workspace->current();
	QTRY_VERIFY(sessionB && sessionB->isAttached());
	QVERIFY(sessionA && !sessionA->isAttached());
	const auto galleryB = sessionB->allImages();
	QCOMPARE(galleryB.size(), 1);
	QCOMPARE(galleryB.first().toMap().value(u"id"_s).toString(), first);
	QSignalSpy resultsB(sessionB, &ChatSession::attachmentResult);
	++expected;
	QTRY_VERIFY2(requestedFirst(b), qPrintable(u"expected %1 requests, got %2; last %3/%4"_s.arg(expected).arg(calls.size())
		.arg(calls.last().value(u"session_id"_s).toString(), calls.last().value(u"image_id"_s).toString())));
	QVERIFY(oldFirstSession.isEmpty() && oldSecondSession.isEmpty());
	const QJsonObject pendingB = calls.last();
	QVERIFY(pendingB.value(u"id"_s) != beforeB.value(u"id"_s));
	QTRY_VERIFY(thumb(b, first));
	const auto stillLoading = [&] {
		const auto* item = thumb(b, first);
		return item && !item->property("ready").toBool() && !item->property("failed").toBool() && resultsB.isEmpty();
	};
	f.fake.fail(beforeB, u"stale"_s, u"attachment_damaged"_s);
	QVERIFY(imageRepliesDelivered(f));
	QVERIFY(late.isEmpty() && detached.done.isEmpty() && stillLoading());
	QCOMPARE(calls.size(), expected);

	f.fake.fail(activeA, u"failed"_s, u"attachment_missing"_s);
	QTRY_COMPARE(detached.done.size(), 1);
	QCOMPARE(late.size(), 1);
	QCOMPARE(late.first().at(0).toString(), first);
	QCOMPARE(late.first().at(1).toString(), u"attachment_missing"_s);
	QVERIFY(stillLoading());
	f.stub.answerImage(pendingB, pngB);
	QTRY_VERIFY(thumb(b, first) && thumb(b, first)->property("ready").toBool());
	QCOMPARE(resultsB.size(), 1);
	QCOMPARE(resultsB.first().at(0).toString(), first);
	QVERIFY(resultsB.first().at(1).toString().isEmpty());

	f.stub.answerImage(successAfterB, png);
	f.fake.fail(damageAfterB, u"stale"_s, u"attachment_damaged"_s);
	QVERIFY(imageRepliesDelivered(f));
	QCOMPARE(late.size(), 1);
	QCOMPARE(resultsB.size(), 1);
	QVERIFY(thumb(b, first) && thumb(b, first)->property("ready").toBool() && !thumb(b, first)->property("failed").toBool());
	QCOMPARE(calls.size(), expected);
	for(const auto& ticket : obsolete)
	{
		QCOMPARE(ticket.done.size(), 1);
	}

	// The socket marker orders replies, not decodes. Read back B's cached bytes via a fresh ticket.
	ImageTicket probe(*provider, b, first);
	QTRY_COMPARE(probe.done.size(), 1);
	QVERIFY(probe.response->errorString().isEmpty());
	std::unique_ptr<QQuickTextureFactory> texture(probe.response->textureFactory());
	QVERIFY(texture != nullptr);
	const QImage decoded = texture->image();
	QVERIFY(!decoded.isNull());
	QCOMPARE(decoded.size(), sizeB);
	QCOMPARE(decoded.pixelColor(sizeB.width() / 2, sizeB.height() / 2), QColor(Qt::green));
	QCOMPARE(resultsB.size(), 2);
	QCOMPARE(resultsB.last().at(0).toString(), first);
	QVERIFY(resultsB.last().at(1).toString().isEmpty());
	QCOMPARE(late.size(), 1);
	QCOMPARE(calls.size(), expected);
	QVERIFY2(warnings.isEmpty(), "Attachment failure or retry emitted QML warnings");
}

void TestMainWindow::lightboxNavigatesZoomsAndResets()
{
	MainFixture f;
	f.stub.setMessages(u"ses_a"_s, QJsonArray{
		QJsonObject{{u"id"_s, u"m1"_s},
		            {u"role"_s, u"user"_s},
		            {u"time"_s, 1},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"image"_s},
		                                               {u"id"_s, u"img_1"_s},
		                                               {u"mime"_s, u"image/png"_s},
		                                               {u"data"_s, QString()},
		                                               {u"size"_s, 1024},
		                                               {u"name"_s, u"first.png"_s}}}}},
		QJsonObject{{u"id"_s, u"m2"_s},
		            {u"role"_s, u"assistant"_s},
		            {u"time"_s, 2},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"tool"_s},
		                                               {u"call_id"_s, u"c1"_s},
		                                               {u"name"_s, u"read"_s},
		                                               {u"input"_s, QJsonObject()},
		                                               {u"state"_s, u"done"_s},
		                                               {u"images"_s, QJsonArray{QJsonObject{{u"id"_s, u"img_2"_s}, {u"mime"_s, u"image/png"_s}, {u"data"_s, QString()}, {u"size"_s, 2048}}}}}}}},
	});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	f.workspace->openSession(u"ses_a"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	QCOMPARE(f.workspace->current()->allImages().size(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* chatView = nullptr;
	QTRY_VERIFY([&] {
		chatView = findByTypePrefix(window->contentItem(), "ChatView");
		return chatView != nullptr;
	}());

	const QVariantMap firstImg = f.workspace->current()->allImages().first().toMap();
	QMetaObject::invokeMethod(chatView, "imageClicked", Q_ARG(QVariant, firstImg));

	QQuickItem* lightbox = nullptr;
	QTRY_VERIFY([&] {
		lightbox = findByTypePrefix(window->contentItem(), "Lightbox");
		return lightbox != nullptr && lightbox->property("shown").toBool();
	}());

	auto* prevBtn = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxPrevButton"_s; });
	auto* nextBtn = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxNextButton"_s; });
	auto* zoomInBtn = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxZoomInButton"_s; });
	auto* zoomOutBtn = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxZoomOutButton"_s; });
	auto* zoomResetBtn = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxZoomResetButton"_s; });
	auto* caption = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxCaption"_s; });
	QVERIFY(prevBtn && nextBtn && zoomInBtn && zoomOutBtn && zoomResetBtn && caption);
	auto* viewport = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxViewport"_s; });
	auto* stage = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxStage"_s; });
	auto* zoomToolbar = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxZoomToolbar"_s; });
	auto* captionPill = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxCaptionPill"_s; });
	auto* closeBtn = findItem(lightbox, [](QQuickItem* i) { return i->objectName() == u"lightboxCloseButton"_s; });
	QVERIFY(viewport && stage && zoomToolbar && captionPill && closeBtn);
	QTRY_VERIFY(qFuzzyCompare(lightbox->opacity(), 1.0));
	QVERIFY(qFuzzyCompare(viewport->width(), lightbox->width()));
	QVERIFY(qFuzzyCompare(viewport->height(), lightbox->height()));
	QVERIFY(prevBtn->z() > viewport->z());
	QVERIFY(nextBtn->z() > viewport->z());
	QVERIFY(zoomToolbar->z() > viewport->z());
	QVERIFY(captionPill->z() > viewport->z());
	QVERIFY(closeBtn->z() > viewport->z());
	QVERIFY(prevBtn->isVisible() && nextBtn->isVisible());
	QVERIFY(caption->property("text").toString().startsWith(u"1 / 2"_s));
	QQuickItem* lightboxPicture = findItem(lightbox, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickImage")
		       && item->property("source").toUrl().toString().contains(u"chatimage"_s);
	});
	QVERIFY(lightboxPicture);
	QTRY_VERIFY([&] {
		const int status = lightboxPicture->property("status").toInt();
		return lightboxPicture->property("source").toUrl().toString().contains(u"img_1"_s)
		       && (status == 1 || status == 3);
	}());
	const auto clickCenter = [&](QQuickItem* item) {
		const QPoint pt = item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint();
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pt);
	};

	// Zoom in -> Zoom out -> Reset.
	clickCenter(zoomInBtn);
	QTRY_VERIFY(lightbox->property("zoom").toReal() > 1.2);
	QCOMPARE(zoomResetBtn->property("text").toString(), u"125%"_s);
	clickCenter(zoomOutBtn);
	QTRY_VERIFY(qFuzzyCompare(lightbox->property("zoom").toReal(), 1.0));
	QTest::keyClick(window, Qt::Key_Equal);
	QTRY_VERIFY(lightbox->property("zoom").toReal() > 1.2);
	clickCenter(zoomResetBtn);
	QTRY_VERIFY(qFuzzyCompare(lightbox->property("zoom").toReal(), 1.0));
	// Touchpad native pinch (even when reported on primary Mouse device) zooms smoothly.
	const QPointF centerScene = lightbox->mapToScene(QPointF(lightbox->width() / 2.0, lightbox->height() / 2.0));
	const QPointF centerGlobal = window->mapToGlobal(centerScene);
	const QPointingDevice* primaryDevice = QPointingDevice::primaryPointingDevice();
	QNativeGestureEvent pinchBegin(Qt::BeginNativeGesture, primaryDevice, 2, centerScene, centerScene, centerGlobal, 0.0, QPointF());
	QNativeGestureEvent pinchZoom(Qt::ZoomNativeGesture, primaryDevice, 2, centerScene, centerScene, centerGlobal, 0.5, QPointF());
	QNativeGestureEvent pinchEnd(Qt::EndNativeGesture, primaryDevice, 2, centerScene, centerScene, centerGlobal, 0.0, QPointF());
	QCoreApplication::sendEvent(window, &pinchBegin);
	QCoreApplication::sendEvent(window, &pinchZoom);
	QCoreApplication::sendEvent(window, &pinchEnd);
	QTRY_VERIFY(lightbox->property("zoom").toReal() > 1.45 && lightbox->property("zoom").toReal() < 1.55);
	// Native pinch must not teleport pan via Qt PinchHandler's scenePressPosition=(0,0) quirk.
	QVERIFY2(qAbs(lightbox->property("panX").toReal()) < 0.5
	             && qAbs(lightbox->property("panY").toReal()) < 0.5,
	         qPrintable(u"pinch jumped pan to (%1, %2)"_s
	                        .arg(lightbox->property("panX").toReal())
	                        .arg(lightbox->property("panY").toReal())));

	// Touchpad two-finger scroll pans in 2D while zoomed without changing zoom.
	const qreal zoomAfterPinch = lightbox->property("zoom").toReal();
	QWheelEvent touchpadPan(centerScene, centerGlobal, QPoint(24, -18), QPoint(48, -36), Qt::NoButton, Qt::NoModifier, Qt::ScrollUpdate, false);
	QCoreApplication::sendEvent(window, &touchpadPan);
	QVERIFY2(qAbs(lightbox->property("panX").toReal() - 24.0) < 0.5,
	         qPrintable(u"panX=%1 panY=%2 zoom=%3 accepted=%4"_s
	                        .arg(lightbox->property("panX").toReal())
	                        .arg(lightbox->property("panY").toReal())
	                        .arg(lightbox->property("zoom").toReal())
	                        .arg(touchpadPan.isAccepted())));
	QVERIFY(qAbs(lightbox->property("panY").toReal() - (-18.0)) < 0.5);
	QWheelEvent touchpadHorizPan(centerScene, centerGlobal, QPoint(16, 0), QPoint(32, 0), Qt::NoButton, Qt::NoModifier, Qt::ScrollUpdate, false);
	QCoreApplication::sendEvent(window, &touchpadHorizPan);
	QVERIFY2(qAbs(lightbox->property("panX").toReal() - 40.0) < 0.5,
	         qPrintable(u"horiz panX=%1 zoom=%2 accepted=%3"_s
	                        .arg(lightbox->property("panX").toReal())
	                        .arg(lightbox->property("zoom").toReal())
	                        .arg(touchpadHorizPan.isAccepted())));
	QVERIFY(qAbs(lightbox->property("zoom").toReal() - zoomAfterPinch) < 0.001);
	// Ctrl+wheel (e.g., Windows Precision Touchpad pinch) zooms smoothly, then reset.
	QWheelEvent ctrlPinch(centerScene, centerGlobal, QPoint(), QPoint(0, 120), Qt::NoButton, Qt::ControlModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(window, &ctrlPinch);
	QTRY_VERIFY(lightbox->property("zoom").toReal() > zoomAfterPinch + 0.2);
	clickCenter(zoomResetBtn);
	QTRY_VERIFY(qFuzzyCompare(lightbox->property("zoom").toReal(), 1.0));

	// Next / Prev navigation resets zoom and updates index & caption.
	QTest::keyClick(window, Qt::Key_Equal);
	QTRY_VERIFY(lightbox->property("zoom").toReal() > 1.2);
	clickCenter(nextBtn);
	QTRY_COMPARE(lightbox->property("currentIndex").toInt(), 1);
	QVERIFY(caption->property("text").toString().startsWith(u"2 / 2"_s));
	QVERIFY(qFuzzyCompare(lightbox->property("zoom").toReal(), 1.0));
	QTRY_VERIFY([&] {
		const int status = lightboxPicture->property("status").toInt();
		return lightboxPicture->property("source").toUrl().toString().contains(u"img_2"_s)
		       && (status == 1 || status == 3);
	}());
	QTest::keyClick(window, Qt::Key_Left);
	QTRY_COMPARE(lightbox->property("currentIndex").toInt(), 0);
	QVERIFY(caption->property("text").toString().startsWith(u"1 / 2"_s));
	// Let async image fetch finish before teardown.
	QTRY_VERIFY([&] {
		const int status = lightboxPicture->property("status").toInt();
		return lightboxPicture->property("source").toUrl().toString().contains(u"img_1"_s)
		       && (status == 1 || status == 3);
	}());
	// Large raster image fits inside safe area at 1x and expands past safe area across full viewport on zoom.
	QImage bigImg(2400, 1800, QImage::Format_RGB32);
	bigImg.fill(Qt::white);
	const QString bigPath = f.dir.filePath(u"big.png"_s);
	QVERIFY(bigImg.save(bigPath, "PNG"));
	const QVariantMap bigEntry{{u"sourceUrl"_s, QUrl::fromLocalFile(bigPath)},
	                           {u"name"_s, u"big.png"_s},
	                           {u"mime"_s, u"image/png"_s},
	                           {u"size"_s, 4096}};
	QMetaObject::invokeMethod(chatView, "imageClicked", Q_ARG(QVariant, bigEntry));
	QTRY_VERIFY([&] {
		return lightboxPicture->property("status").toInt() == 1
		       && lightboxPicture->property("implicitWidth").toReal() >= 2400.0;
	}());
	const qreal fitWidth = lightbox->property("fitWidth").toReal();
	const qreal fitHeight = lightbox->property("fitHeight").toReal();
	QVERIFY(fitWidth > 0.0 && fitHeight > 0.0);
	QTRY_VERIFY(stage->width() <= fitWidth + 1.0 && stage->height() <= fitHeight + 1.0);
	for(int i = 0; i < 4; ++i)
	{
		QTest::keyClick(window, Qt::Key_Equal);
	}
	QTRY_VERIFY(lightbox->property("zoom").toReal() >= 2.0);
	QTRY_VERIFY(stage->width() > fitWidth + 1.0 || stage->height() > fitHeight + 1.0);
	QVERIFY(qFuzzyCompare(viewport->width(), lightbox->width()));
	QVERIFY(qFuzzyCompare(viewport->height(), lightbox->height()));
	QVERIFY2(warningSpy.isEmpty(), "Lightbox navigation or zoom emitted QML warnings");
}

void TestMainWindow::sidebarHistoryFilterMenuAndCustomHeightCollapseWork()
{
	MainFixture f;
	f.stub.setSession(u"ses_a"_s, sessionInfoJson(u"ses_a"_s, {.name = u"Planner"_s, .cwd = u"/work"_s, .createdAt = 1}));
	for(int i = 0; i < 10; ++i)
	{
		f.stub.add(u"ses_extra_%1"_s.arg(i), 10 + i);
	}
	f.stub.addHistory(u"hist_spawned"_s, sessionInfoJson(u"hist_spawned"_s, {.name = u"worker-spawned"_s, .title = u"Spawned job"_s, .cwd = u"/work"_s, .createdAt = 5, .live = false, .parent = u"ses_a"_s}));
	f.stub.addHistory(u"hist_other"_s, sessionInfoJson(u"hist_other"_s, {.name = u"Other dir job"_s, .cwd = u"/other"_s, .createdAt = 6, .live = false}));
	f.stub.broadcastSessions();
	f.workspace->refreshHistory();
	QTRY_COMPARE(f.workspace->history()->rowCount(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	auto* sidebar = findByTypePrefix(window->contentItem(), "Sidebar_QMLTYPE");
	QVERIFY(sidebar);
	auto* runningList = findItem(sidebar, [](QQuickItem* i) { return i->objectName() == u"runningList"_s; });
	auto* historyHeader = findItem(sidebar, [](QQuickItem* i) { return i->objectName() == u"historySectionHeader"_s; });
	auto* historyBody = findItem(sidebar, [](QQuickItem* i) { return i->objectName() == u"historyBody"_s; });
	auto* filterBtn = findItem(sidebar, [](QQuickItem* i) { return i->objectName() == u"historyFilterButton"_s; });
	QVERIFY(runningList && historyHeader && historyBody && filterBtn);

	// 1) HistoryRow displays "· ⟲ Planner" and distinct peerName for spawned session.
	QTRY_VERIFY(findItem(historyBody, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickText")
		       && item->property("text").toString().contains(u"\u27f2 Planner · worker-spawned"_s);
	}) != nullptr);

	// 2) Scheme B history filter menu toggles User-created and Only current directory.
	const auto clickCenter = [&](QQuickItem* item) {
		const QPoint pt = item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint();
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pt);
	};
	clickCenter(filterBtn);
	QObject* filterMenu = filterBtn->findChild<QObject*>(u"historyFilterMenu"_s);
	QVERIFY(filterMenu);
	QTRY_VERIFY(filterMenu->property("opened").toBool());
	QQuickItem* contentItem = filterMenu->property("contentItem").value<QQuickItem*>();
	QVERIFY(contentItem);
	auto* userFilterItem = findItem(contentItem, [](QQuickItem* i) { return i->objectName() == u"historyFilterUser"_s; });
	QVERIFY(userFilterItem);
	QQuickItem* historyRow = findByTypePrefix(historyBody, "HistoryRow_QMLTYPE");
	QVERIFY(historyRow);
	const QString initialSessionId = f.workspace->currentId();
	const QPointF userFilterCenter = userFilterItem->mapToScene(QPointF(userFilterItem->width() / 2.0, userFilterItem->height() / 2.0));
	const QPointF rowTopLeft = historyRow->mapToScene(QPointF(0.0, 0.0));
	const QPointF rowBottomRight = historyRow->mapToScene(QPointF(historyRow->width(), historyRow->height()));
	QVERIFY(userFilterCenter.x() >= rowTopLeft.x() && userFilterCenter.x() <= rowBottomRight.x());
	QVERIFY(userFilterCenter.y() >= rowTopLeft.y() && userFilterCenter.y() <= rowBottomRight.y());

	// Clicking inside non-item padding of historyFilterMenu neither closes nor clicks through to HistoryRow.
	const QPoint menuTopPad = contentItem->mapToScene(QPointF(contentItem->width() / 2.0, 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, menuTopPad);
	QTest::qWait(40);
	QVERIFY(filterMenu->property("opened").toBool());
	QCOMPARE(f.workspace->currentId(), initialSessionId);

	clickCenter(userFilterItem);
	QTRY_VERIFY(!filterMenu->property("opened").toBool());
	QTRY_VERIFY(!filterMenu->property("visible").toBool());
	QTRY_COMPARE(f.workspace->historyCreatorFilter(), u"user"_s);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 1);
	QVERIFY(sidebar->property("historyFilterActive").toBool());
	QCOMPARE(f.workspace->currentId(), initialSessionId);

	// Reset filter so multiple HistoryRows exist, then verify ContextMenu modal click blocking and action triggering.
	f.workspace->setHistoryFilter(u"all"_s, false);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 2);
	QQuickItem* historyList = findItem(historyBody, [](QQuickItem* i) { return i->objectName() == u"historyList"_s; });
	QVERIFY(historyList);
	QPointer<QQuickItem> spawnedRowPtr;
	QQuickItem* otherRow = nullptr;
	QTRY_VERIFY([&] {
		spawnedRowPtr = findItem(historyList, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("HistoryRow_QMLTYPE")
			       && item->property("sessionId").toString() == u"hist_spawned"_s;
		});
		otherRow = findItem(historyList, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("HistoryRow_QMLTYPE")
			       && item->property("sessionId").toString() == u"hist_other"_s;
		});
		return spawnedRowPtr != nullptr && otherRow != nullptr;
	}());
	QVERIFY(spawnedRowPtr->property("detailText").toString().contains(u"\u27f2 Planner · worker-spawned"_s));
	QVERIFY(!otherRow->property("detailText").toString().contains(u"Other dir job"_s));
	QPointer<QObject> rowMenu;
	for(QObject* ch : spawnedRowPtr->children())
	{
		if(QByteArray(ch->metaObject()->className()).startsWith("ContextMenu_QMLTYPE"))
		{
			rowMenu = ch;
			break;
		}
	}
	QVERIFY(rowMenu);
	QMetaObject::invokeMethod(rowMenu.data(), "openAt", Q_ARG(QPointF, QPointF(10.0, 10.0)));
	QTRY_VERIFY(rowMenu->property("opened").toBool());
	// Clicking a point on a HistoryRow strictly outside the ContextMenu rect dismisses the menu without opening that row.
	QQuickItem* rowMenuContent = rowMenu->property("contentItem").value<QQuickItem*>();
	QVERIFY(rowMenuContent);
	const QRectF menuRect(rowMenuContent->mapToScene(QPointF(0.0, 0.0)),
	                      QSizeF(rowMenu->property("width").toReal(), rowMenu->property("height").toReal()));
	const QRectF otherRowRect(otherRow->mapToScene(QPointF(0.0, 0.0)), QSizeF(otherRow->width(), otherRow->height()));
	QQuickItem* outsideTargetRow = !menuRect.contains(otherRowRect.center()) ? otherRow : spawnedRowPtr.data();
	const QRectF targetRect(outsideTargetRow->mapToScene(QPointF(0.0, 0.0)),
	                        QSizeF(outsideTargetRow->width(), outsideTargetRow->height()));
	const QPoint outsideRowPt(qRound(targetRect.right() - 10.0), qRound(targetRect.center().y()));
	QVERIFY(targetRect.contains(outsideRowPt));
	QVERIFY(!menuRect.contains(outsideRowPt));
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, outsideRowPt);
	QTRY_VERIFY(!rowMenu->property("opened").toBool());
	QTRY_VERIFY(!rowMenu->property("visible").toBool());
	QCOMPARE(f.workspace->currentId(), initialSessionId);

	// Pressing Escape closes the modal ContextMenu cleanly.
	QMetaObject::invokeMethod(rowMenu.data(), "openAt", Q_ARG(QPointF, QPointF(10.0, 10.0)));
	QTRY_VERIFY(rowMenu->property("opened").toBool());
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!rowMenu->property("opened").toBool());
	QTRY_VERIFY(!rowMenu->property("visible").toBool());
	QCOMPARE(f.workspace->currentId(), initialSessionId);

	// Re-open ContextMenu over HistoryRow and click an action entry -> triggers filter without opening underlying row.
	QMetaObject::invokeMethod(rowMenu.data(), "openAt", Q_ARG(QPointF, QPointF(10.0, 10.0)));
	QTRY_VERIFY(rowMenu->property("opened").toBool());
	rowMenuContent = rowMenu->property("contentItem").value<QQuickItem*>();
	QVERIFY(rowMenuContent);
	QQuickItem* filterCreatorEntry = findItem(rowMenuContent, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickText")
		       && item->property("text").toString() == u"Filter history by creator"_s;
	});
	QVERIFY(filterCreatorEntry);
	clickCenter(filterCreatorEntry);
	QTRY_COMPARE(f.workspace->historyCreatorFilter(), u"creator"_s);
	QVERIFY(rowMenu && spawnedRowPtr);
	QTRY_VERIFY(rowMenu && !rowMenu->property("opened").toBool());
	QTRY_VERIFY(rowMenu && !rowMenu->property("visible").toBool());
	QCOMPARE(f.workspace->currentId(), initialSessionId);

	f.workspace->setHistoryFilter(u"all"_s, false);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 2);

	// 3) Custom running height smoothly animates to remainingAfterTodo when History collapses, then back on expand.
	f.workspace->settings()->setSidebarRunningHeight(180);
	QTRY_COMPARE(qRound(runningList->height()), 180);
	clickCenter(historyHeader);
	QTRY_VERIFY(!f.workspace->settings()->sidebarHistoryExpanded());
	QVERIFY(runningList->height() < sidebar->property("remainingAfterTodo").toReal());
	QTRY_COMPARE(qRound(runningList->height()), qRound(sidebar->property("remainingAfterTodo").toReal()));
	QTRY_VERIFY(!historyBody->isVisible());

	clickCenter(historyHeader);
	QTRY_VERIFY(f.workspace->settings()->sidebarHistoryExpanded());
	QVERIFY(runningList->height() > 180.0);
	QTRY_COMPARE(qRound(runningList->height()), 180);
	QVERIFY2(warningSpy.isEmpty(), "Sidebar filter menu or custom-height collapse emitted QML warnings");
}

void TestMainWindow::splitViewSidebarToggleBlursFadesAndFreezesLayoutWidth()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1200, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QQuickItem* tile = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("arrived").toBool() && !candidate->property("resizingLayout").toBool())
			{
				tile = candidate;
				return true;
			}
		}
		return false;
	}());
	QQuickItem* pane = findByTypePrefix(tile, "SessionPane");
	QVERIFY(pane);
	QTRY_VERIFY(qFuzzyCompare(pane->property("layoutWidth").toReal(), tile->property("settledLayoutWidth").toReal()));
	const qreal initialSettledWidth = tile->property("settledLayoutWidth").toReal();
	QVERIFY(initialSettledWidth > 100.0);

	// Collapsing the sidebar keeps opacity 1.0 (no blur/fade), freezes layoutWidth, then settles to wider width.
	f.workspace->commands()->run(u"sidebar"_s);
	QTRY_VERIFY(tile->property("resizingLayout").toBool());
	QVERIFY(qFuzzyCompare(pane->property("opacity").toReal(), 1.0));
	QVERIFY(!pane->property("resizeBlurAmount").isValid());
	QCOMPARE(pane->property("layoutWidth").toReal(), initialSettledWidth);

	QTRY_VERIFY_WITH_TIMEOUT(!tile->property("resizingLayout").toBool(), 2000);
	const qreal collapsedSettledWidth = tile->property("settledLayoutWidth").toReal();
	QVERIFY(collapsedSettledWidth > initialSettledWidth + 50.0);
	QVERIFY(qFuzzyCompare(collapsedSettledWidth, tile->property("paneTargetWidth").toReal()));
	QVERIFY(qFuzzyCompare(pane->property("opacity").toReal(), 1.0));
	QVERIFY(!pane->property("resizeBlurAmount").isValid());
	QTRY_VERIFY(qFuzzyCompare(pane->property("layoutWidth").toReal(), pane->width()));

	// Expanding the sidebar keeps opacity 1.0 (no blur/fade), freezes layoutWidth, then settles back to initial width.
	f.workspace->commands()->run(u"sidebar"_s);
	QTRY_VERIFY(tile->property("resizingLayout").toBool());
	QVERIFY(qFuzzyCompare(pane->property("opacity").toReal(), 1.0));
	QVERIFY(!pane->property("resizeBlurAmount").isValid());
	QCOMPARE(pane->property("layoutWidth").toReal(), collapsedSettledWidth);

	QTRY_VERIFY_WITH_TIMEOUT(!tile->property("resizingLayout").toBool(), 2000);
	QVERIFY(qFuzzyCompare(tile->property("settledLayoutWidth").toReal(), initialSettledWidth));
	QVERIFY(qFuzzyCompare(pane->property("opacity").toReal(), 1.0));
	QVERIFY(!pane->property("resizeBlurAmount").isValid());
	QTRY_VERIFY(qFuzzyCompare(pane->property("layoutWidth").toReal(), pane->width()));

	// Rapid double-toggle of sidebar in split view settles cleanly to initial width without warnings.
	f.workspace->commands()->run(u"sidebar"_s);
	f.workspace->commands()->run(u"sidebar"_s);
	QTRY_VERIFY_WITH_TIMEOUT(!tile->property("resizingLayout").toBool(), 2000);
	QVERIFY(qFuzzyCompare(tile->property("settledLayoutWidth").toReal(), initialSettledWidth));
	QVERIFY(qFuzzyCompare(pane->property("opacity").toReal(), 1.0));
	QVERIFY(!pane->property("resizeBlurAmount").isValid());
	QVERIFY2(warningSpy.isEmpty(), "Split-view sidebar toggle transition emitted QML warnings");
}

void TestMainWindow::backendDialogSwitchAndStatusPillActionWorkWithoutWarnings()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	// Open BackendDialog via SettingsDialog "Switch backend..." button.
	f.workspace->openDialog(u"settings"_s);
	QQuickItem* settingsDialog = nullptr;
	QTRY_VERIFY([&] {
		settingsDialog = findByTypePrefix(window->contentItem(), "SettingsDialog_QMLTYPE");
		return settingsDialog != nullptr && settingsDialog->isVisible();
	}());
	QQuickItem* settingsPanel = findByTypePrefix(settingsDialog, "QQuickRectangle");
	QVERIFY(settingsPanel);
	QTRY_VERIFY(settingsPanel->property("shown").toBool()
	            && qFuzzyCompare(settingsPanel->scale(), 1.0)
	            && qFuzzyCompare(settingsPanel->property("dropOffset").toReal() + 1.0, 1.0));
	QQuickItem* scroller = findByTypePrefix(settingsDialog, "QQuickFlickable");
	QVERIFY(scroller);
	QQuickItem* switchBtn = nullptr;
	QQuickItem* versionText = nullptr;
	QQuickItem* githubBtn = nullptr;
	QTRY_VERIFY([&] {
		switchBtn = findItem(settingsDialog, [](QQuickItem* item) { return item->objectName() == u"settingsSwitchBackendButton"_s; });
		versionText = findItem(settingsDialog, [](QQuickItem* item) { return item->objectName() == u"settingsVersionText"_s; });
		githubBtn = findItem(settingsDialog, [](QQuickItem* item) { return item->objectName() == u"settingsGithubButton"_s; });
		return switchBtn != nullptr && switchBtn->isVisible()
		    && versionText != nullptr && versionText->isVisible()
		    && githubBtn != nullptr && githubBtn->isVisible();
	}());
	QCOMPARE(f.workspace->backendVersion(), refgui::test::FakeServerVersion);
	const QString prevAppVersion = QCoreApplication::applicationVersion();
	const auto restoreAppVersion = qScopeGuard([&] { QCoreApplication::setApplicationVersion(prevAppVersion); });
	QCOMPARE(versionText->property("text").toString(), u"ref %1"_s.arg(refgui::test::FakeServerVersion));
	QCoreApplication::setApplicationVersion(refgui::test::FakeServerVersion);
	QTRY_COMPARE(versionText->property("text").toString(), u"ref %1"_s.arg(refgui::test::FakeServerVersion));
	QCoreApplication::setApplicationVersion(u"0.2.6-client"_s);
	QTRY_COMPARE(versionText->property("text").toString(), u"ref-gui 0.2.6-client · backend %1"_s.arg(refgui::test::FakeServerVersion));
	QCoreApplication::setApplicationVersion(prevAppVersion);
	QQuickItem* contentItem = scroller->property("contentItem").value<QQuickItem*>();
	QVERIFY(contentItem);
	QTRY_VERIFY(scroller->property("contentHeight").toReal() + 1.0
	            >= switchBtn->mapToItem(contentItem, QPointF(0.0, 0.0)).y() + switchBtn->height());
	const QPointF inContent = switchBtn->mapToItem(contentItem, QPointF(0.0, 0.0));
	const qreal viewH = scroller->height();
	const qreal maxY = std::max(0.0, scroller->property("contentHeight").toReal() - viewH);
	scroller->setProperty("contentY", std::clamp(inContent.y() - viewH / 2.0 + switchBtn->height() / 2.0, 0.0, maxY));
	QCoreApplication::processEvents();
	const QPointF switchCenterF = switchBtn->mapToScene(QPointF(switchBtn->width() / 2.0, switchBtn->height() / 2.0));
	const qreal scrollerTop = scroller->mapToScene(QPointF(0.0, 0.0)).y();
	const qreal scrollerBottom = scrollerTop + viewH;
	QVERIFY(switchCenterF.y() > scrollerTop && switchCenterF.y() < scrollerBottom);
	QVERIFY(switchCenterF.y() >= 0.0 && switchCenterF.y() < window->height());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, switchCenterF.toPoint());
	QTRY_COMPARE(f.workspace->dialog(), u"backend"_s);

	QQuickItem* backendDialog = nullptr;
	QTRY_VERIFY([&] {
		backendDialog = findByTypePrefix(window->contentItem(), "BackendDialog_QMLTYPE");
		return backendDialog != nullptr && backendDialog->isVisible();
	}());
	QQuickItem* backendPanel = findByTypePrefix(backendDialog, "QQuickRectangle");
	QVERIFY(backendPanel);
	QTRY_VERIFY(backendPanel->property("shown").toBool()
	            && qFuzzyCompare(backendPanel->scale(), 1.0)
	            && qFuzzyCompare(backendPanel->property("dropOffset").toReal() + 1.0, 1.0));
	QQuickItem* urlField = nullptr;
	QQuickItem* tempBtn = nullptr;
	QTRY_VERIFY([&] {
		urlField = findItem(backendDialog, [](QQuickItem* item) { return item->objectName() == u"backendUrlField"_s; });
		tempBtn = findItem(backendDialog, [](QQuickItem* item) { return item->objectName() == u"backendTemporaryButton"_s; });
		return urlField != nullptr && tempBtn != nullptr && tempBtn->isVisible();
	}());

	// Invalid URL shows inline error without closing.
	urlField->setProperty("text", u"http://bad-scheme"_s);
	const QPoint tempCenter = tempBtn->mapToScene(QPointF(tempBtn->width() / 2.0, tempBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, tempCenter);
	QCOMPARE(f.workspace->dialog(), u"backend"_s);
	QVERIFY(!urlField->property("errorText").toString().isEmpty());

	// Valid URL switches temporarily to a second FakeBackend.
	FakeBackend secondFake;
	StubMainServer secondStub(secondFake);
	secondStub.add(u"ses_second"_s, 5);
	urlField->setProperty("text", secondFake.url().toString());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, tempCenter);
	QTRY_COMPARE(f.workspace->dialog(), QString());
	QCOMPARE(f.workspace->backendSource(), u"temporary"_s);
	QTRY_COMPARE(f.workspace->connectionState(), u"connected"_s);
	QTRY_VERIFY(f.workspace->sessions()->indexOf(u"ses_second"_s) >= 0);

	// Disconnected StatusPill shows "Switch Backend..." action button that opens BackendDialog.
	QVERIFY(f.workspace->switchBackend(u"ws://127.0.0.1:1/"_s, {}, false));
	QTRY_VERIFY(f.workspace->connectionState() != u"connected"_s);
	QQuickItem* pillBtn = nullptr;
	QTRY_VERIFY([&] {
		pillBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"statusPillActionButton"_s; });
		if(pillBtn == nullptr || !pillBtn->isVisible())
		{
			return false;
		}
		QQuickItem* pill = pillBtn->parentItem();
		return pill != nullptr && pill->isVisible() && qFuzzyCompare(pill->opacity(), 1.0);
	}());
	const QPoint pillCenter = pillBtn->mapToScene(QPointF(pillBtn->width() / 2.0, pillBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pillCenter);
	QTRY_COMPARE(f.workspace->dialog(), u"backend"_s);

	QVERIFY2(warningSpy.isEmpty(), "BackendDialog or StatusPill emitted QML warnings");
}

void TestMainWindow::stashButtonDialogAndSplitFilterCapsuleWorkWithoutWarnings()
{
	MainFixture f;
	f.stub.setSession(u"ses_child"_s, sessionInfoJson(u"ses_child"_s, {.title = u"Child"_s, .createdAt = 3, .parent = u"ses_a"_s}));
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	// Split view filter capsule filters by User-created and All without warnings.
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);

	QQuickItem* userPill = nullptr;
	QQuickItem* allPill = nullptr;
	QTRY_VERIFY([&] {
		userPill = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"splitFilterUser"_s; });
		allPill = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"splitFilterAll"_s; });
		return userPill != nullptr && allPill != nullptr && userPill->isVisible();
	}());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, userPill->mapToScene(QPointF(userPill->width() / 2.0, userPill->height() / 2.0)).toPoint());
	QTRY_COMPARE(f.workspace->splitFilter(), u"user"_s);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 1);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, allPill->mapToScene(QPointF(allPill->width() / 2.0, allPill->height() / 2.0)).toPoint());
	QTRY_COMPARE(f.workspace->splitFilter(), u"all"_s);
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);
	f.workspace->toggleSplit();
	QTRY_VERIFY(!f.workspace->isSplitView());

	// Sidebar stash button is positioned to the left of New session and folder buttons;
	// left-click stashes all running sessions and second left-click opens StashDialog.
	QQuickItem* stashBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"sidebarStashButton"_s; });
	QQuickItem* newSessionBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"sidebarNewSessionButton"_s; });
	QQuickItem* folderBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->property("iconName").toString() == u"folder-open"_s; });
	QVERIFY(stashBtn && newSessionBtn && folderBtn);
	QVERIFY(stashBtn->x() < newSessionBtn->x());
	QVERIFY(newSessionBtn->x() < folderBtn->x());
	QVERIFY(stashBtn->x() + stashBtn->width() <= newSessionBtn->x());
	QVERIFY(newSessionBtn->x() + newSessionBtn->width() <= folderBtn->x());
	const QPoint stashCenter = stashBtn->mapToScene(QPointF(stashBtn->width() / 2.0, stashBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, stashCenter);
	QTRY_COMPARE(f.workspace->stash()->groupCount(), 1);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 0);

	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, stashCenter);
	QTRY_COMPARE(f.workspace->dialog(), u"stash"_s);
	QQuickItem* newGroupBtn = nullptr;
	QTRY_VERIFY([&] {
		newGroupBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"newStashGroupButton"_s; });
		return newGroupBtn != nullptr && newGroupBtn->isVisible();
	}());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, newGroupBtn->mapToScene(QPointF(newGroupBtn->width() / 2.0, newGroupBtn->height() / 2.0)).toPoint());
	QTRY_COMPARE(f.workspace->stash()->groupCount(), 2);

	// Dragging a stashed member to Running restores it; dragging outside both columns removes it.
	QQuickItem* stashDialog = findByTypePrefix(window->contentItem(), "StashDialog");
	QQuickItem* runningCol = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"stashRunningColumn"_s; });
	QVERIFY(stashDialog && runningCol);
	QTest::qWait(300);
	auto findMemberRow = [&](const QString& sid) {
		return findItem(stashDialog, [&sid](QQuickItem* item) {
			return item->objectName() == u"stashMemberRow"_s && item->property("sessionId").toString() == sid && item->isVisible();
		});
	};
	QQuickItem* memberA = nullptr;
	QTRY_VERIFY([&] {
		memberA = findMemberRow(u"ses_a"_s);
		return memberA != nullptr && memberA->height() > 0.0;
	}());
	const QPoint startA = memberA->mapToScene(QPointF(24.0, memberA->height() / 2.0)).toPoint();
	const QPoint runningPt = runningCol->mapToScene(QPointF(runningCol->width() / 2.0, runningCol->height() / 2.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, startA);
	QTest::mouseMove(window, startA + QPoint(-12, 0));
	QTest::mouseMove(window, runningPt);
	QTRY_COMPARE(stashDialog->property("dropTargetKind").toString(), u"restore"_s);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, runningPt);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 1);
	QCOMPARE(f.workspace->stash()->groupIdsForSession(u"ses_a"_s).size(), 1);

	QQuickItem* memberB = nullptr;
	QTRY_VERIFY([&] {
		memberB = findMemberRow(u"ses_b"_s);
		return memberB != nullptr && memberB->height() > 0.0;
	}());
	const QPoint startB = memberB->mapToScene(QPointF(24.0, memberB->height() / 2.0)).toPoint();
	const QPoint outsidePt(8, 8);
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, startB);
	QTest::mouseMove(window, startB + QPoint(-12, 0));
	QTest::mouseMove(window, outsidePt);
	QTRY_COMPARE(stashDialog->property("dropTargetKind").toString(), u"outside"_s);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, outsidePt);
	QTRY_VERIFY(f.workspace->stash()->groupIdsForSession(u"ses_b"_s).isEmpty());
	QCOMPARE(f.workspace->sessions()->rowCount(), 1);

	// Dragging a stashed member onto the bottom half of an existing running row inserts at index 1.
	auto findRunningRow = [&](const QString& sid) {
		return findItem(stashDialog, [&sid](QQuickItem* item) {
			return item->objectName() == u"stashRunningRow"_s && item->property("sessionId").toString() == sid && item->isVisible();
		});
	};
	auto runningIds = [&]() {
		QStringList out;
		const auto* model = f.workspace->sessions();
		for(int row = 0; row < model->rowCount(); ++row)
		{
			out.append(model->index(row).data(refgui::workspace::SessionListModel::SessionIdRole).toString());
		}
		return out;
	};
	// Wait for ses_b's remove/displaced transitions (Motion.standard) to settle before grabbing coordinates.
	QTRY_VERIFY(findMemberRow(u"ses_b"_s) == nullptr);
	QTest::qWait(300);
	QQuickItem* runningA = nullptr;
	QQuickItem* memberChild = nullptr;
	QTRY_VERIFY([&] {
		runningA = findRunningRow(u"ses_a"_s);
		memberChild = findMemberRow(u"ses_child"_s);
		return runningA != nullptr && runningA->height() > 0.0 && runningA->opacity() > 0.99 && memberChild != nullptr && memberChild->height() > 0.0;
	}());
	const QPoint startChild = memberChild->mapToScene(QPointF(24.0, memberChild->height() / 2.0)).toPoint();
	const QPoint bottomHalfA = runningA->mapToScene(QPointF(runningA->width() / 2.0, runningA->height() - 6.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, startChild);
	QTest::mouseMove(window, startChild + QPoint(-12, 0));
	QTest::mouseMove(window, bottomHalfA);
	QTRY_COMPARE(stashDialog->property("dropTargetKind").toString(), u"restore"_s);
	QTRY_COMPARE(stashDialog->property("dropIndex").toInt(), 1);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, bottomHalfA);
	QTRY_COMPARE(runningIds(), (QStringList{u"ses_a"_s, u"ses_child"_s}));

	// Dragging a running row within the left column reorders running sessions directly.
	QQuickItem* runningChild = nullptr;
	QTRY_VERIFY([&] {
		runningA = findRunningRow(u"ses_a"_s);
		runningChild = findRunningRow(u"ses_child"_s);
		return runningA != nullptr && runningChild != nullptr && runningChild->y() > runningA->y() && runningChild->opacity() > 0.99;
	}());
	const QPoint startRunChild = runningChild->mapToScene(QPointF(24.0, runningChild->height() / 2.0)).toPoint();
	const QPoint topHalfA = runningA->mapToScene(QPointF(runningA->width() / 2.0, 8.0)).toPoint();
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, startRunChild);
	QTest::mouseMove(window, startRunChild + QPoint(0, -10));
	QTest::mouseMove(window, topHalfA);
	QTRY_COMPARE(stashDialog->property("dropTargetKind").toString(), u"reorderRunning"_s);
	QTRY_COMPARE(stashDialog->property("dropIndex").toInt(), 0);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, topHalfA);
	QTRY_COMPARE(runningIds(), (QStringList{u"ses_child"_s, u"ses_a"_s}));

	QTest::qWait(50);
	QCOMPARE(f.workspace->dialog(), u"stash"_s);
	QVERIFY2(warningSpy.isEmpty(), "Stash UI or split filter capsule emitted QML warnings");
}

void TestMainWindow::floatingBallModeExpandsAndCollapsesInSingleWindowWithoutWarnings()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	// Enter floating ball mode via topbar button.
	QQuickItem* floatBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingBallButton"_s; });
	QVERIFY(floatBtn);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, floatBtn->mapToScene(QPointF(floatBtn->width() / 2.0, floatBtn->height() / 2.0)).toPoint());
	QTRY_VERIFY(f.workspace->isFloatingMode());
	QTRY_VERIFY(!window->isVisible());

	QQuickWindow* ballWin = nullptr;
	QQuickItem* ballRoot = nullptr;
	QQuickItem* panelRoot = nullptr;
	QTRY_VERIFY([&] {
		ballWin = window->findChild<QQuickWindow*>(u"floatingBallWindow"_s);
		ballRoot = ballWin ? findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingBallRoot"_s; }) : nullptr;
		panelRoot = ballWin ? findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingPanelRoot"_s; }) : nullptr;
		return ballWin != nullptr && ballWin->isVisible()
		       && ballRoot != nullptr && ballRoot->isVisible()
		       && panelRoot != nullptr && !panelRoot->isVisible()
		       && qRound(ballRoot->width()) == 56 && qRound(ballRoot->height()) == 56;
	}());
	QCOMPARE(window->findChild<QQuickWindow*>(u"floatingHoverCard"_s), nullptr);
	QCOMPARE(window->findChild<QQuickWindow*>(u"floatingPanelWindow"_s), nullptr);
	QVERIFY(ballWin->flags().testFlag(Qt::WindowStaysOnTopHint));
	QCOMPARE(ballWin->width(), 56);
	QCOMPARE(ballWin->height(), 56);
	QVERIFY(QTest::qWaitForWindowExposed(ballWin));
	ballWin->requestActivate();
	QCoreApplication::processEvents();
	const QPoint initialBallPos = ballWin->position();

	// Hover ball: stays 56x56 with no separate hover window.
	QTest::mouseMove(ballWin, QPoint(28, 28));
	QTest::qWait(180);
	QCOMPARE(window->findChild<QQuickWindow*>(u"floatingHoverCard"_s), nullptr);
	QCOMPARE(ballWin->width(), 56);
	QCOMPARE(ballWin->height(), 56);
	QVERIFY(ballRoot->isVisible());
	QVERIFY(!panelRoot->isVisible());

	// Click ball: same window expands to 380x520 mini panel.
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, QPoint(28, 28), 20);
	QTRY_VERIFY([&] {
		return ballWin->isVisible()
		       && ballWin->width() == 380 && ballWin->height() == 520
		       && panelRoot->isVisible() && !ballRoot->isVisible()
		       && panelRoot->scale() > 0.999 && panelRoot->opacity() > 0.999;
	}());
	QCOMPARE(window->findChild<QQuickWindow*>(u"floatingBallWindow"_s), ballWin);
	QVERIFY(QTest::qWaitForWindowExposed(ballWin));
	ballWin->requestActivate();
	QCoreApplication::processEvents();

	// Foreground session is open: detach button is visible; clicking it moves session to background
	// and reveals the running sessions list without warnings.
	QVERIFY(f.workspace->current() != nullptr);
	QQuickItem* detachBtn = nullptr;
	QTRY_VERIFY([&] {
		detachBtn = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingDetachButton"_s; });
		return detachBtn != nullptr && detachBtn->isVisible();
	}());
	QQuickItem* sessionList = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingSessionList"_s; });
	QVERIFY(sessionList);
	QVERIFY(!sessionList->isVisible());
	const QPoint detachCenter = detachBtn->mapToScene(QPointF(detachBtn->width() / 2.0, detachBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, detachCenter);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, detachCenter, 20);
	QTRY_VERIFY(f.workspace->current() == nullptr);
	QTRY_VERIFY(sessionList->isVisible());

	// Click collapse button while current() == nullptr: same window collapses back to 56x56 ball.
	QQuickItem* collapseBtn = nullptr;
	QTRY_VERIFY([&] {
		collapseBtn = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingCollapseButton"_s; });
		return collapseBtn != nullptr && collapseBtn->isVisible();
	}());
	QCOMPARE(collapseBtn->property("iconName").toString(), u"minus"_s);
	const QPoint collapseCenter = collapseBtn->mapToScene(QPointF(collapseBtn->width() / 2.0, collapseBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, collapseCenter);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, collapseCenter, 20);
	QTRY_VERIFY([&] {
		return ballWin->isVisible()
		       && ballWin->width() == 56 && ballWin->height() == 56
		       && ballRoot->isVisible() && !panelRoot->isVisible()
		       && ballRoot->scale() > 0.999 && ballRoot->opacity() > 0.999;
	}());
	QCOMPARE(window->findChild<QQuickWindow*>(u"floatingBallWindow"_s), ballWin);
	QCOMPARE(f.workspace->current(), nullptr);
	if(!QGuiApplication::platformName().startsWith(u"wayland"_s))
	{
		QCOMPARE(ballWin->position(), initialBallPos);
	}

	// Custom floatingBallSize updates collapsed ball dimensions and resets cleanly.
	f.workspace->settings()->setFloatingBallSize(72);
	QTRY_COMPARE(ballWin->width(), 72);
	QTRY_COMPARE(ballWin->height(), 72);
	f.workspace->settings()->setFloatingBallSize(56);
	QTRY_COMPARE(ballWin->width(), 56);
	QTRY_COMPARE(ballWin->height(), 56);

	// Click ball again -> expands to 380x520 without auto-attaching a background session.
	QTest::mouseMove(ballWin, QPoint(28, 28));
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, QPoint(28, 28), 20);
	QTRY_VERIFY([&] {
		return ballWin->isVisible()
		       && ballWin->width() == 380 && ballWin->height() == 520
		       && panelRoot->isVisible() && !ballRoot->isVisible()
		       && panelRoot->scale() > 0.999 && panelRoot->opacity() > 0.999;
	}());
	QCOMPARE(f.workspace->current(), nullptr);
	QTRY_VERIFY(sessionList->isVisible());

	// Click a row in floatingSessionList -> opens session into foreground and hides the list.
	QQuickItem* sessionRow = nullptr;
	QTRY_VERIFY([&] {
		sessionRow = findItem(sessionList, [](QQuickItem* item) {
			return item->objectName() == u"floatingSessionRow"_s && item->isVisible() && item->height() > 0.0;
		});
		return sessionRow != nullptr;
	}());
	const QPoint rowCenter = sessionRow->mapToScene(QPointF(sessionRow->width() / 2.0, sessionRow->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, rowCenter);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, rowCenter, 20);
	QTRY_VERIFY(f.workspace->current() != nullptr);
	QTRY_VERIFY(!sessionList->isVisible());

	QQuickItem* returnBtn = nullptr;
	QTRY_VERIFY([&] {
		returnBtn = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingReturnButton"_s; });
		return returnBtn != nullptr && returnBtn->isVisible();
	}());
	const QPoint returnCenter = returnBtn->mapToScene(QPointF(returnBtn->width() / 2.0, returnBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, returnCenter);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, returnCenter, 20);
	QTRY_VERIFY(window->isVisible());
	QTRY_VERIFY(!ballWin->isVisible());

	// Enter Split View, detach current so tiles remain, then enter floating mode.
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	f.workspace->detachCurrent();
	QTRY_VERIFY(f.workspace->current() == nullptr);
	f.workspace->setFloatingMode(true);
	QTRY_VERIFY(f.workspace->isFloatingMode());
	QTRY_VERIFY(!window->isVisible());
	QTRY_VERIFY([&] {
		return ballWin->isVisible()
		       && ballWin->width() == 56 && ballWin->height() == 56
		       && ballWin->minimumWidth() == 56 && ballWin->maximumWidth() == 56
		       && ballWin->minimumHeight() == 56 && ballWin->maximumHeight() == 56
		       && ballRoot->isVisible() && !panelRoot->isVisible();
	}());
	QVERIFY(QTest::qWaitForWindowExposed(ballWin));
	ballWin->requestActivate();
	QCoreApplication::processEvents();

	// Right-clicking the 56x56 ball opens floatingBallContextMenu as a separate top-level window >= 150px wide.
	QTest::mouseMove(ballWin, QPoint(28, 28));
	QTest::mouseClick(ballWin, Qt::RightButton, Qt::NoModifier, QPoint(28, 28), 20);
	QQuickWindow* menuWin = nullptr;
	QTRY_VERIFY([&] {
		menuWin = window->findChild<QQuickWindow*>(u"floatingBallContextMenu"_s);
		return menuWin != nullptr && menuWin->isVisible() && menuWin->width() >= 150;
	}());
	QCOMPARE(window->findChild<QQuickWindow*>(u"floatingHoverCard"_s), nullptr);
	QCOMPARE(window->findChild<QQuickWindow*>(u"floatingPanelWindow"_s), nullptr);
	QVERIFY(menuWin->flags().testFlag(Qt::WindowStaysOnTopHint));
	QVERIFY(QTest::qWaitForWindowExposed(menuWin));
	menuWin->requestActivate();
	QCoreApplication::processEvents();
	QList<QQuickItem*> ballMenuEntries;
	findItem(menuWin->contentItem(), [&ballMenuEntries](QQuickItem* item) {
		if(item->objectName() == u"floatingBallMenuEntry"_s)
		{
			ballMenuEntries.append(item);
		}
		return false;
	});
	QCOMPARE(ballMenuEntries.size(), 3);
	for(QQuickItem* entry : ballMenuEntries)
	{
		QVERIFY(entry->width() > 0.0);
		QVERIFY(qAbs(entry->width() - ballMenuEntries.first()->width()) < 0.5);
	}
	QTest::keyClick(menuWin, Qt::Key_Escape);
	QTRY_VERIFY(!menuWin->isVisible());

	// Left-click ball to expand mini panel in Split View, then click a floatingSessionRow -> leaves split and opens session.
	QTest::mouseMove(ballWin, QPoint(28, 28));
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, QPoint(28, 28), 20);
	QTRY_VERIFY([&] {
		return ballWin->isVisible()
		       && ballWin->width() == 380 && ballWin->height() == 520
		       && ballWin->minimumWidth() == 380 && ballWin->maximumWidth() == 380
		       && ballWin->minimumHeight() == 520 && ballWin->maximumHeight() == 520
		       && panelRoot->isVisible() && !ballRoot->isVisible()
		       && panelRoot->scale() > 0.999 && panelRoot->opacity() > 0.999;
	}());
	QTRY_VERIFY(sessionList->isVisible());
	QQuickItem* splitRow = nullptr;
	QTRY_VERIFY([&] {
		splitRow = findItem(sessionList, [](QQuickItem* item) {
			return item->objectName() == u"floatingSessionRow"_s && item->isVisible() && item->height() > 0.0;
		});
		return splitRow != nullptr;
	}());
	const QPoint splitRowCenter = splitRow->mapToScene(QPointF(splitRow->width() / 2.0, splitRow->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, splitRowCenter);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, splitRowCenter, 20);
	QTRY_VERIFY(!f.workspace->isSplitView());
	QTRY_VERIFY(f.workspace->current() != nullptr);
	QTRY_VERIFY(!sessionList->isVisible());

	// Return to full window cleanly after leaving split via mini panel.
	QTRY_VERIFY(returnBtn->isVisible());
	const QPoint returnCenter2 = returnBtn->mapToScene(QPointF(returnBtn->width() / 2.0, returnBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, returnCenter2);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, returnCenter2, 20);
	QTRY_VERIFY(window->isVisible());
	QTRY_VERIFY(!ballWin->isVisible());
	QCoreApplication::processEvents();
	QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);

	QVERIFY2(warningSpy.isEmpty(), "FloatingBallWindow emitted QML warnings");
}

void TestMainWindow::switchingToLongSessionJumpsToEndAndScrubberJumpLoadsPage()
{
	MainFixture f;
	f.workspace->settings()->setMessageWindowSize(50);

	constexpr int Total = 150;
	constexpr int StartSeq = 100;
	QJsonArray allMessages;
	for(int i = 0; i < Total; ++i)
	{
		allMessages.append(QJsonObject{{u"id"_s, u"m_%1"_s.arg(i)},
		                               {u"role"_s, u"user"_s},
		                               {u"time"_s, 10 + i},
		                               {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Long message %1\nSecond line"_s.arg(i)}, {u"time"_s, 10 + i}}}}});
	}
	f.stub.setPagedMessages(u"ses_b"_s, allMessages, StartSeq, QJsonArray{});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* chatView = nullptr;
	QTRY_VERIFY([&] {
		chatView = findByTypePrefix(window->contentItem(), "ChatView");
		return chatView != nullptr && chatView->property("maxContentY").toReal() > chatView->property("minContentY").toReal() + 200.0;
	}());

	// Scroll ses_a away from the end so switching to ses_b tests resetting following and snapping to the bottom.
	const qreal minYA = chatView->property("minContentY").toReal();
	QMetaObject::invokeMethod(chatView, "scrollTo", Q_ARG(QVariant, minYA), Q_ARG(QVariant, false));
	QTRY_VERIFY(!chatView->property("following").toBool());
	QVERIFY(!chatView->property("atYEnd").toBool());
	QVERIFY(chatView->property("contentY").toReal() < chatView->property("maxContentY").toReal() - 100.0);

	f.stub.clearRangeRequests();
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QTRY_VERIFY([&] {
		return chatView->property("sessionId").toString() == u"ses_b"_s
		       && chatView->property("count").toInt() == (Total - StartSeq) * 2
		       && chatView->property("following").toBool()
		       && chatView->property("atYEnd").toBool()
		       && chatView->property("contentY").toReal() > chatView->property("minContentY").toReal() + 1000.0;
	}());
	QTest::qWait(150);
	QVERIFY(f.stub.rangeRequests().isEmpty());

	QAbstractItemModel* model = f.workspace->current()->blocks();
	QVERIFY(model);
	QCOMPARE(model->index(0, 0).data(refgui::session::ConversationModel::KindRole).toString(), u"user"_s);
	QCOMPARE(model->index(0, 0).data(refgui::session::ConversationModel::SeqRole).toInt(), StartSeq);
	QCOMPARE(f.workspace->current()->totalMessages(), Total);
	QCOMPARE(f.workspace->current()->loadedStart(), StartSeq);
	QCOMPARE(f.workspace->current()->loadedEnd(), Total);
	QVERIFY(!f.workspace->current()->hasNewer());

	// Drag the vertical scrubber handle to the top and release to jump to message 1.
	QQuickItem* scrollBar = findItem(chatView, [](QQuickItem* item) { return item->objectName() == u"chatScrollBar"_s; });
	QVERIFY(scrollBar);
	QQuickItem* handle = findByTypePrefix(scrollBar, "ScrollHandle");
	QVERIFY(handle);
	QTRY_VERIFY(handle->height() > 2.0 && scrollBar->height() > 50.0);
	QTRY_VERIFY(qAbs(scrollBar->property("displayFraction").toReal() - 1.0) < 0.001);
	QVERIFY(scrollBar->property("sizeRatio").toReal() >= 0.04 && scrollBar->property("sizeRatio").toReal() < 0.5);
	QCOMPARE(scrollBar->parentItem(), chatView);
	QCOMPARE(scrollBar->height(), chatView->height());
	const QPoint handleCenter = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	const QPoint barTop(handleCenter.x(), scrollBar->mapToScene(QPointF(0.0, 4.0)).toPoint().y());
	QTest::mouseMove(window, handleCenter);
	QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, handleCenter);
	QTRY_VERIFY(scrollBar->property("pressed").toBool());
	QTest::mouseMove(window, barTop);
	QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, barTop);
	QTRY_VERIFY(!scrollBar->property("pressed").toBool());

	QTRY_VERIFY(!chatView->property("following").toBool());
	QTRY_VERIFY(!f.stub.rangeRequests().isEmpty());
	QTRY_COMPARE(f.workspace->current()->loadedStart(), 0);
	QCOMPARE(f.workspace->current()->loadedEnd(), 50);
	QVERIFY(f.workspace->current()->hasNewer());
	QCOMPARE(model->index(0, 0).data(refgui::session::ConversationModel::SeqRole).toInt(), 0);
	QTRY_VERIFY(chatView->property("contentY").toReal() < chatView->property("minContentY").toReal() + 200.0);
	QTRY_VERIFY(scrollBar->property("displayFraction").toReal() >= 0.0 && scrollBar->property("displayFraction").toReal() < 0.5);
	QVERIFY2(warningSpy.isEmpty(), "Long session switch and scrubber jump emitted QML warnings");
}

void TestMainWindow::floatingMiniComposerDismissesAndSummonsCleanly()
{
	MainFixture f;
	f.stub.setMessages(u"ses_a"_s, QJsonArray{QJsonObject{{u"id"_s, u"m_1"_s},
	                                                     {u"role"_s, u"assistant"_s},
	                                                     {u"time"_s, 10},
	                                                     {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Hello from mini panel"_s}, {u"time"_s, 10}}}}}});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->setFloatingMode(true);
	QTRY_VERIFY(f.workspace->isFloatingMode());
	QQuickWindow* ballWin = nullptr;
	QQuickItem* panelRoot = nullptr;
	QTRY_VERIFY([&] {
		ballWin = window->findChild<QQuickWindow*>(u"floatingBallWindow"_s);
		panelRoot = ballWin ? findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingPanelRoot"_s; }) : nullptr;
		return ballWin != nullptr && ballWin->isVisible() && panelRoot != nullptr;
	}());
	QVERIFY(QTest::qWaitForWindowExposed(ballWin));
	ballWin->requestActivate();
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, QPoint(28, 28), 20);
	QTRY_VERIFY(ballWin->width() == 380 && ballWin->height() == 520 && panelRoot->isVisible());
	ballWin->requestActivate();
	QTRY_VERIFY(ballWin->isActive());

	QQuickItem* pane = nullptr;
	QQuickItem* statusLine = nullptr;
	QQuickItem* posBtn = nullptr;
	QQuickItem* composerLoader = nullptr;
	QQuickItem* switcher = nullptr;
	QQuickItem* composerItem = nullptr;
	QQuickItem* inputArea = nullptr;
	QTRY_VERIFY([&] {
		pane = findByTypePrefix(ballWin->contentItem(), "SessionPane");
		statusLine = pane ? findByTypePrefix(pane, "StatusLine") : nullptr;
		posBtn = statusLine ? findByTypePrefix(statusLine, "MessagePositionButton") : nullptr;
		composerLoader = pane ? findItem(pane, [](QQuickItem* item) { return item->objectName() == u"composerLoader"_s; }) : nullptr;
		switcher = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingSessionSwitcher"_s; });
		composerItem = pane ? findByTypePrefix(pane, "Composer") : nullptr;
		inputArea = qobject_cast<QQuickItem*>(ballWin->activeFocusItem());
		return pane != nullptr && statusLine != nullptr && posBtn != nullptr && posBtn->isVisible() && composerLoader != nullptr
		       && switcher != nullptr && composerItem != nullptr && inputArea != nullptr && inputArea->hasActiveFocus();
	}());
	QCOMPARE(findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingComposerSummonBar"_s; }), nullptr);
	QTRY_VERIFY(pane->property("composerShown").toBool());
	QTRY_VERIFY(qAbs(panelRoot->scale() - 1.0) < 0.001);
	const QPoint headerGapPt = switcher->mapToScene(QPointF(switcher->width() + 4.0, switcher->height() / 2.0)).toPoint();
	QVERIFY(headerGapPt.y() < 44);
	QTest::mouseMove(ballWin, headerGapPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, headerGapPt, 20);
	QTRY_VERIFY(!pane->property("composerShown").toBool());
	QTRY_VERIFY(composerLoader->height() < 1.0);
	QVERIFY(statusLine->isVisible());
	QTRY_VERIFY(qAbs(statusLine->mapToScene(QPointF(0.0, statusLine->height())).y() - pane->mapToScene(QPointF(0.0, pane->height())).y()) < 1.0);
	QVERIFY(!inputArea->hasActiveFocus());
	// Clicking the header blank area again keeps mini composer dismissed (fixed hide, never toggles open).
	QTest::mouseMove(ballWin, headerGapPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, headerGapPt, 20);
	QTest::qWait(30);
	QVERIFY(!pane->property("composerShown").toBool());
	QVERIFY(composerLoader->height() < 1.0);

	// 2) Clicking StatusLine blank area re-opens and focuses mini composer; clicking StatusLine while open keeps it open.
	const auto clickStatusBlank = [&] {
		const QPoint pt = statusLine->mapToScene(QPointF(statusLine->width() / 2.0, statusLine->height() / 2.0)).toPoint();
		QTest::mouseMove(ballWin, pt);
		QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, pt, 20);
	};
	clickStatusBlank();
	QTRY_VERIFY(pane->property("composerShown").toBool());
	QTRY_VERIFY(inputArea->hasActiveFocus());
	// Focus returns before StatusLine has moved clear of the expanding composer's buttons.
	auto* box = findItem(composerItem, [](QQuickItem* item) { return item->property("fullHeight").isValid(); });
	QVERIFY(box);
	QTRY_COMPARE(box->height(), box->property("fullHeight").toReal());
	clickStatusBlank();
	QCoreApplication::processEvents();
	QVERIFY(pane->property("composerShown").toBool());

	// 3) Clicking resize edge dismisses mini composer (when supported by platform).
	if(!QGuiApplication::platformName().startsWith(u"wayland"_s))
	{
		const QPoint bottomEdgePt(ballWin->width() / 2, ballWin->height() - 2);
		QTest::mouseMove(ballWin, bottomEdgePt);
		QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, bottomEdgePt, 20);
		QTRY_VERIFY(!pane->property("composerShown").toBool());
		QTRY_VERIFY(composerLoader->height() < 1.0);
		clickStatusBlank();
		QTRY_VERIFY(pane->property("composerShown").toBool());
	}
	// 4) Clicking non-interactive chat area while composer is open keeps it open; once dismissed,
	// StatusLine buttons still work without summoning, while clicking non-interactive chat area
	// (aligned with Tile.qml) or pressing a printable key summons it back.
	QQuickItem* chatView = findByTypePrefix(pane, "ChatView");
	QVERIFY(chatView);
	const QPoint chatBlankPt = chatView->mapToScene(QPointF(12.0, chatView->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, chatBlankPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, chatBlankPt, 20);
	QCoreApplication::processEvents();
	QVERIFY(pane->property("composerShown").toBool());

	QTest::mouseMove(ballWin, headerGapPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, headerGapPt, 20);
	QTRY_VERIFY(!pane->property("composerShown").toBool());
	QTRY_VERIFY(composerLoader->height() < 1.0);
	QVERIFY(statusLine->isVisible());

	const QPoint posBtnPt = posBtn->mapToScene(QPointF(posBtn->width() / 2.0, posBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, posBtnPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, posBtnPt, 20);
	QTRY_VERIFY(ballWin->activeFocusItem() && ballWin->activeFocusItem()->objectName() == u"jumpToMessageInput"_s);
	QVERIFY(!pane->property("composerShown").toBool());
	QTest::keyClick(ballWin, Qt::Key_Escape);
	QTRY_VERIFY(!ballWin->activeFocusItem() || ballWin->activeFocusItem()->objectName() != u"jumpToMessageInput"_s);
	QVERIFY(!pane->property("composerShown").toBool());
	QTest::keyClick(ballWin, Qt::Key_Escape);
	QCoreApplication::processEvents();
	QVERIFY(!pane->property("composerShown").toBool());

	const QPoint dismissedChatBlankPt = chatView->mapToScene(QPointF(12.0, chatView->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, dismissedChatBlankPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, dismissedChatBlankPt, 20);
	QTRY_VERIFY(pane->property("composerShown").toBool());
	QTRY_VERIFY(inputArea->hasActiveFocus());

	QTest::mouseMove(ballWin, headerGapPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, headerGapPt, 20);
	QTRY_VERIFY(!pane->property("composerShown").toBool());
	QTRY_VERIFY(composerLoader->height() < 1.0);
	QTest::keyClick(ballWin, Qt::Key_I);
	QTRY_VERIFY(pane->property("composerShown").toBool());
	QTRY_VERIFY(inputArea->hasActiveFocus());

	// 5) Switching to another session restores mini composer default shown state.
	QTest::mouseMove(ballWin, headerGapPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, headerGapPt, 20);
	QTRY_VERIFY(!pane->property("composerShown").toBool());
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QTRY_VERIFY(pane->property("composerShown").toBool());

	QVERIFY2(warningSpy.isEmpty(), "Floating mini composer dismiss/summon emitted QML warnings");
}

void TestMainWindow::narrowSplitFilterCapsuleClampsWithoutOverlapAndUsesCollapseIcon()
{
	MainFixture f;
	f.stub.setSession(u"ses_child"_s, sessionInfoJson(u"ses_child"_s, {.title = u"Child"_s, .createdAt = 3, .parent = u"ses_a"_s}));
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(640, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QTRY_COMPARE(f.workspace->tiles()->rowCount(), 2);

	QQuickItem* capsule = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"splitFilterCapsule"_s; });
	QQuickItem* compactBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"splitFilterCompactButton"_s; });
	QQuickItem* splitBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->property("iconName").toString() == u"split"_s; });
	QQuickItem* leaveZoomBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->property("iconName").toString() == u"tile-collapse"_s; });
	QVERIFY(capsule && compactBtn && splitBtn && leaveZoomBtn);
	QTRY_VERIFY(capsule->isVisible());

	// Verify clamping before activating a creator filter (macOS has no right-side WindowControls,
	// so at 640px the default pills may still fit while Linux/Windows already enter compact mode).
	QTRY_VERIFY(capsule->mapToScene(QPointF(capsule->width(), 0.0)).x() <= splitBtn->mapToScene(QPointF(0.0, 0.0)).x());

	// Activating a creator filter adds the creator pill so fullNeededWidth exceeds maxWidth on all platforms.
	f.workspace->setSplitFilter(u"ses_a"_s);
	QTRY_VERIFY(capsule->property("compactMode").toBool());
	QTRY_VERIFY(compactBtn->isVisible());
	QTRY_VERIFY(capsule->mapToScene(QPointF(capsule->width(), 0.0)).x() <= splitBtn->mapToScene(QPointF(0.0, 0.0)).x());
	const QPoint compactPt = compactBtn->mapToScene(QPointF(compactBtn->width() / 2.0, compactBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, compactPt);
	QTRY_VERIFY(capsule->property("compactMode").toBool());
	QTest::keyClick(window, Qt::Key_Escape);
	QCoreApplication::processEvents();
	QVERIFY2(warningSpy.isEmpty(), "Narrow split filter capsule emitted QML warnings");
}

void TestMainWindow::floatingBallTitleFollowsUnifiedFallbackWithoutWarnings()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->setFloatingMode(true);
	QTRY_VERIFY(f.workspace->isFloatingMode());
	QQuickWindow* ballWin = nullptr;
	QQuickItem* ballRoot = nullptr;
	QQuickItem* panelRoot = nullptr;
	QTRY_VERIFY([&] {
		ballWin = window->findChild<QQuickWindow*>(u"floatingBallWindow"_s);
		ballRoot = ballWin ? findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingBallRoot"_s; }) : nullptr;
		panelRoot = ballWin ? findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingPanelRoot"_s; }) : nullptr;
		return ballWin != nullptr && ballWin->isVisible() && ballRoot != nullptr && ballRoot->isVisible() && panelRoot != nullptr
		       && qRound(ballRoot->width()) == 56 && qRound(ballRoot->height()) == 56;
	}());
	QVERIFY(QTest::qWaitForWindowExposed(ballWin));
	ballWin->requestActivate();
	QCoreApplication::processEvents();

	QTest::mouseMove(ballWin, QPoint(28, 28));
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, QPoint(28, 28), 20);
	QTRY_VERIFY(panelRoot->isVisible() && ballWin->width() == 380 && panelRoot->opacity() > 0.999);
	QQuickItem* titleLabel = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingSessionTitle"_s; });
	QVERIFY(titleLabel);
	QCOMPARE(titleLabel->property("text").toString(), u"Session ses_a"_s);

	const auto pushInfo = [&](const QString& title, const QString& name, const QString& cwd) {
		const QJsonObject info = sessionInfoJson(u"ses_a"_s, {.name = name, .title = title, .cwd = cwd, .attached = 1});
		f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, info}}}});
	};
	pushInfo(QString(), QString(), u"/home/user/my-repo"_s);
	QTRY_COMPARE(titleLabel->property("text").toString(), u"my-repo"_s);
	pushInfo(QString(), u"worker-1"_s, u"/home/user/my-repo"_s);
	QTRY_COMPARE(titleLabel->property("text").toString(), u"worker-1"_s);
	pushInfo(u"Fix  parser\nbug"_s, u"worker-1"_s, u"/home/user/my-repo"_s);
	QTRY_COMPARE(titleLabel->property("text").toString(), u"Fix parser bug"_s);
	pushInfo(QString(), QString(), QString());
	QTRY_COMPARE(titleLabel->property("text").toString(), u"ses_a"_s);

	f.workspace->renameSession(u"ses_a"_s, u"Renamed via RPC"_s);
	QTRY_COMPARE(titleLabel->property("text").toString(), u"Renamed via RPC"_s);

	f.workspace->detachCurrent();
	QTRY_COMPARE(titleLabel->property("text").toString(), u"Running sessions"_s);
	f.workspace->setFloatingMode(false);
	QTRY_VERIFY(window->isVisible());
	QCoreApplication::processEvents();
	QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	QVERIFY2(warningSpy.isEmpty(), "FloatingBallWindow title fallback emitted QML warnings");
}

void TestMainWindow::sessionRowSubtitleShowsPeerNameOnlyWhenDistinctAndNonUrgent()
{
	MainFixture f;
	const qint64 busySince = QDateTime::currentMSecsSinceEpoch() - 5000;
	QJsonObject sesA = sessionInfoJson(u"ses_a"_s, {.name = u"worker-alpha"_s, .title = u"Session ses_a"_s, .createdAt = 1});
	QJsonObject sesB = sessionInfoJson(u"ses_b"_s, {.name = u"worker-beta"_s, .title = QString(), .createdAt = 2});
	QJsonObject sesC = sessionInfoJson(u"ses_c"_s, {.name = u"worker-gamma"_s, .title = u"Working task"_s, .createdAt = 3, .state = u"running"_s});
	sesC.insert(u"busy_since"_s, busySince);
	f.stub.setSession(u"ses_a"_s, sesA);
	f.stub.setSession(u"ses_b"_s, sesB);
	f.stub.setSession(u"ses_c"_s, sesC);
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	QVERIFY(QTest::qWaitForWindowExposed(window));

	auto* runningList = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"runningList"_s; });
	QVERIFY(runningList);
	const auto findRow = [&](const QString& sessionId) -> QQuickItem* {
		return findItem(runningList, [&sessionId](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("SessionRow_QMLTYPE")
			       && item->property("sessionId").toString() == sessionId;
		});
	};
	QQuickItem* rowA = nullptr;
	QQuickItem* rowB = nullptr;
	QQuickItem* rowC = nullptr;
	QTRY_VERIFY([&] {
		rowA = findRow(u"ses_a"_s);
		rowB = findRow(u"ses_b"_s);
		rowC = findRow(u"ses_c"_s);
		return rowA != nullptr && rowB != nullptr && rowC != nullptr;
	}());

	QTRY_COMPARE(rowA->property("subtitle").toString(), u"work · worker-alpha"_s);
	QTRY_COMPARE(rowB->property("subtitle").toString(), u"work"_s);
	QTRY_VERIFY([&] {
		const QString sub = rowC->property("subtitle").toString();
		return sub.startsWith(u"work · "_s) && sub.endsWith(u" · worker-gamma"_s) && sub != u"work · worker-gamma"_s;
	}());

	sesA[u"status"_s] = QJsonObject{{u"state"_s, u"waiting_question"_s}};
	f.stub.setSession(u"ses_a"_s, sesA);
	f.stub.broadcastSessions();
	QTRY_COMPARE(rowA->property("subtitle").toString(), u"Waiting for your answer"_s);
	QVERIFY2(warningSpy.isEmpty(), "SessionRow peer-name subtitle test emitted QML warnings");
}

void TestMainWindow::messagePositionPopupSteppersAndQuickButtonsJumpCleanly()
{
	MainFixture f;
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* chatView = nullptr;
	QQuickItem* posBtn = nullptr;
	QTRY_VERIFY([&] {
		chatView = findByTypePrefix(window->contentItem(), "ChatView");
		QQuickItem* statusLine = findByTypePrefix(window->contentItem(), "StatusLine");
		posBtn = statusLine ? findByTypePrefix(statusLine, "MessagePositionButton") : nullptr;
		return chatView != nullptr && posBtn != nullptr && posBtn->isVisible()
		       && chatView->property("bottomVisibleSeq").toInt() == 48;
	}());

	QObject* popupObj = nullptr;
	for(QObject* ch : posBtn->children())
	{
		if(ch->objectName() == u"messagePositionPopup"_s)
		{
			popupObj = ch;
			break;
		}
	}
	QVERIFY(popupObj);

	const auto openPopup = [&]() {
		const QPoint btnCenter = posBtn->mapToScene(QPointF(posBtn->width() / 2.0, posBtn->height() / 2.0)).toPoint();
		QTest::mouseMove(window, btnCenter);
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, btnCenter);
		QTRY_VERIFY(popupObj->property("opened").toBool());
	};

	openPopup();
	QQuickItem* popupContent = popupObj->property("contentItem").value<QQuickItem*>();
	QVERIFY(popupContent);
	QQuickItem* input = findItem(popupContent, [](QQuickItem* item) { return item->objectName() == u"jumpToMessageInput"_s; });
	QQuickItem* decBtn = findItem(popupContent, [](QQuickItem* item) { return item->objectName() == u"jumpToMessageDecButton"_s; });
	QQuickItem* incBtn = findItem(popupContent, [](QQuickItem* item) { return item->objectName() == u"jumpToMessageIncButton"_s; });
	QQuickItem* topBtn = findItem(popupContent, [](QQuickItem* item) { return item->objectName() == u"jumpToFirstButton"_s; });
	QQuickItem* bottomBtn = findItem(popupContent, [](QQuickItem* item) { return item->objectName() == u"jumpToLatestButton"_s; });
	QQuickItem* goBtn = findItem(popupContent, [](QQuickItem* item) { return item->objectName() == u"jumpToMessageGoButton"_s; });
	QVERIFY(input && decBtn && incBtn && topBtn && bottomBtn && goBtn);
	QTRY_VERIFY(input->hasActiveFocus());
	QCOMPARE(input->property("text").toString(), u"48"_s);
	QCOMPARE(topBtn->property("text").toString(), u"Top"_s);
	QCOMPARE(bottomBtn->property("text").toString(), u"Bottom"_s);
	QCOMPARE(goBtn->property("text").toString(), u"Go"_s);
	QVERIFY(decBtn->isEnabled());
	QVERIFY(!incBtn->isEnabled());
	QVERIFY(qAbs(incBtn->opacity() - 0.4) < 0.01);

	// Clicking `-` decrements without closing; arrow keys step +1/-1.
	const QPoint decPt = decBtn->mapToScene(QPointF(decBtn->width() / 2.0, decBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(window, decPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, decPt);
	QCOMPARE(input->property("text").toString(), u"47"_s);
	QVERIFY(popupObj->property("opened").toBool());
	QVERIFY(incBtn->isEnabled());

	QTest::keyClick(window, Qt::Key_Up);
	QCOMPARE(input->property("text").toString(), u"48"_s);
	QVERIFY(!incBtn->isEnabled());
	QTest::keyClick(window, Qt::Key_Down);
	QCOMPARE(input->property("text").toString(), u"47"_s);

	// Clicking Top jumps to message 1 and closes.
	const QPoint topPt = topBtn->mapToScene(QPointF(topBtn->width() / 2.0, topBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(window, topPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, topPt);
	QTRY_VERIFY(!popupObj->property("opened").toBool());
	QTRY_VERIFY(!chatView->property("following").toBool());
	QTRY_VERIFY(chatView->property("contentY").toReal() < chatView->property("minContentY").toReal() + 100.0);

	// Empty input uses displaySeq as baseline for +/-, and `1` disables `-`.
	openPopup();
	QTRY_VERIFY(input->hasActiveFocus());
	const int baselineSeq = posBtn->property("displaySeq").toInt();
	QVERIFY(baselineSeq > 1 && baselineSeq < 48);
	input->setProperty("text", QString());
	const QPoint decPt2 = decBtn->mapToScene(QPointF(decBtn->width() / 2.0, decBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(window, decPt2);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, decPt2);
	QCOMPARE(input->property("text").toString(), QString::number(baselineSeq - 1));
	QVERIFY(popupObj->property("opened").toBool());

	input->setProperty("text", u"1"_s);
	QVERIFY(!decBtn->isEnabled());
	QVERIFY(qAbs(decBtn->opacity() - 0.4) < 0.01);
	const QPoint incPt = incBtn->mapToScene(QPointF(incBtn->width() / 2.0, incBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(window, incPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, incPt);
	QCOMPARE(input->property("text").toString(), u"2"_s);
	const QPoint goPt = goBtn->mapToScene(QPointF(goBtn->width() / 2.0, goBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(window, goPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, goPt);
	QTRY_VERIFY(!popupObj->property("opened").toBool());

	// Clicking Bottom jumps to the tail and re-engages following.
	openPopup();
	const QPoint bottomPt = bottomBtn->mapToScene(QPointF(bottomBtn->width() / 2.0, bottomBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(window, bottomPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, bottomPt);
	QTRY_VERIFY(!popupObj->property("opened").toBool());
	QTRY_VERIFY(chatView->property("following").toBool());
	QTRY_COMPARE(chatView->property("bottomVisibleSeq").toInt(), 48);
	QVERIFY2(warningSpy.isEmpty(), "MessagePositionButton stepper test emitted QML warnings");
}

void TestMainWindow::sessionRowTileBarMatchesTileRootColorInSplitView()
{
	MainFixture f;
	f.stub.setSession(u"ses_a"_s, sessionInfoJson(u"ses_a"_s, {.title = u"Foreground"_s, .createdAt = 1, .attached = 1}));
	f.stub.setSession(u"ses_b"_s, sessionInfoJson(u"ses_b"_s, {.title = u"Parent"_s, .createdAt = 2}));
	f.stub.setSession(u"ses_c"_s, sessionInfoJson(u"ses_c"_s, {.title = u"Child"_s, .createdAt = 3, .parent = u"ses_b"_s}));
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	QObject* theme = engine.singletonInstance<QObject*>(u"RefGui"_s, u"Theme"_s);
	QVERIFY(theme);

	f.workspace->settings()->setTheme(refgui::workspace::Settings::Dark);
	QTRY_VERIFY(theme->property("dark").toBool());
	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());

	auto* runningList = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"runningList"_s; });
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(runningList != nullptr && tileGrid != nullptr);

	const auto findRow = [&](const QString& sessionId) -> QQuickItem* {
		return findItem(runningList, [&sessionId](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("SessionRow_QMLTYPE")
			       && item->property("sessionId").toString() == sessionId;
		});
	};
	const auto findBar = [](QQuickItem* row) -> QQuickItem* {
		return findItem(row, [](QQuickItem* item) { return item->objectName() == u"sessionRowTileBar"_s; });
	};

	QQuickItem* rowForeground = nullptr;
	QQuickItem* rowParent = nullptr;
	QQuickItem* rowChild = nullptr;
	QQuickItem* barForeground = nullptr;
	QQuickItem* barParent = nullptr;
	QQuickItem* barChild = nullptr;
	QQuickItem* tileForeground = nullptr;
	QQuickItem* tileParent = nullptr;
	QQuickItem* tileChild = nullptr;
	QTRY_VERIFY([&] {
		rowForeground = findRow(u"ses_a"_s);
		rowParent = findRow(u"ses_b"_s);
		rowChild = findRow(u"ses_c"_s);
		barForeground = findBar(rowForeground);
		barParent = findBar(rowParent);
		barChild = findBar(rowChild);
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		tileForeground = nullptr;
		tileParent = nullptr;
		tileChild = nullptr;
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("leaving").toBool())
			{
				continue;
			}
			const QString id = candidate->property("sessionId").toString();
			if(id == u"ses_a"_s)
			{
				tileForeground = candidate;
			}
			else if(id == u"ses_b"_s)
			{
				tileParent = candidate;
			}
			else if(id == u"ses_c"_s)
			{
				tileChild = candidate;
			}
		}
		return rowForeground != nullptr && rowParent != nullptr && rowChild != nullptr
		       && barForeground != nullptr && barParent != nullptr && barChild != nullptr
		       && tileForeground == nullptr && tileParent != nullptr && tileChild != nullptr
		       && tileChild->property("hasRoot").toBool()
		       && qFuzzyCompare(barForeground->opacity(), 0.0)
		       && qFuzzyCompare(barParent->opacity(), 1.0) && qFuzzyCompare(barChild->opacity(), 1.0);
	}());
	QVERIFY(!tileParent->property("hasRoot").toBool());

	const QColor mutedDark = theme->property("textMuted").value<QColor>();
	const QColor tileRootDark = tileChild->property("rootColor").value<QColor>();
	QVERIFY(mutedDark.isValid() && mutedDark != theme->property("surface").value<QColor>()
	        && mutedDark != theme->property("background").value<QColor>());
	QVERIFY(tileRootDark.isValid() && tileRootDark.alpha() > 0 && tileRootDark != mutedDark);
	QTRY_COMPARE(barParent->property("color").value<QColor>(), mutedDark);
	QTRY_COMPARE(barChild->property("color").value<QColor>(), tileRootDark);

	f.workspace->settings()->setTheme(refgui::workspace::Settings::Light);
	QTRY_VERIFY(!theme->property("dark").toBool());
	const QColor mutedLight = theme->property("textMuted").value<QColor>();
	const QColor tileRootLight = tileChild->property("rootColor").value<QColor>();
	QVERIFY(mutedLight.isValid() && mutedLight != mutedDark
	        && mutedLight != theme->property("surface").value<QColor>()
	        && mutedLight != theme->property("background").value<QColor>());
	QVERIFY(tileRootLight.isValid() && tileRootLight.alpha() > 0 && tileRootLight != mutedLight);
	QTRY_COMPARE(barParent->property("color").value<QColor>(), mutedLight);
	QTRY_COMPARE(barChild->property("color").value<QColor>(), tileRootLight);
	QVERIFY2(warningSpy.isEmpty(), "SessionRow tile bar color test emitted QML warnings");
}

void TestMainWindow::sessionRowSplitClickTogglesTileFocusUnlessZoomed()
{
	MainFixture f;
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QVERIFY(f.workspace->focusedTileId().isEmpty());

	auto* runningList = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"runningList"_s; });
	QVERIFY(runningList != nullptr);
	QQuickItem* rowB = nullptr;
	QTRY_VERIFY([&] {
		rowB = findItem(runningList, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("SessionRow_QMLTYPE")
			       && item->property("sessionId").toString() == u"ses_b"_s;
		});
		return rowB != nullptr && rowB->isVisible() && rowB->width() > 0.0 && rowB->height() > 0.0
		       && rowB->property("isTile").toBool();
	}());
	QVERIFY(!rowB->property("isCurrent").toBool());

	const auto clickRowB = [&](qreal xFactor) {
		const QPoint pt = rowB->mapToScene(QPointF(rowB->width() * xFactor, rowB->height() / 2.0)).toPoint();
		QTest::mouseMove(window, pt);
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pt);
	};

	// 1) First click on a background tile's SessionRow focuses it and highlights the row.
	clickRowB(0.25);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QTRY_VERIFY(rowB->property("isCurrent").toBool());
	QVERIFY(!rowB->property("renaming").toBool());

	// 2) Second click on the already-focused SessionRow clears focus without leaving split view.
	QTest::qWait(QGuiApplication::styleHints()->mouseDoubleClickInterval() + 50);
	clickRowB(0.50);
	QTRY_COMPARE(f.workspace->focusedTileId(), QString());
	QTRY_VERIFY(!rowB->property("isCurrent").toBool());
	QVERIFY(f.workspace->isSplitView());
	QVERIFY(!rowB->property("renaming").toBool());

	// 3) When that tile is zoomed, clicking its SessionRow keeps it zoomed and focused.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->zoomedId(), u"ses_b"_s);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QTRY_VERIFY(rowB->property("isCurrent").toBool());

	QTest::qWait(QGuiApplication::styleHints()->mouseDoubleClickInterval() + 50);
	clickRowB(0.25);
	QTest::qWait(50);
	QCOMPARE(f.workspace->zoomedId(), u"ses_b"_s);
	QCOMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QVERIFY(rowB->property("isCurrent").toBool());
	QVERIFY(f.workspace->isSplitView());
	QVERIFY(!rowB->property("renaming").toBool());

	QVERIFY2(warningSpy.isEmpty(), "SessionRow split click toggle test emitted QML warnings");
}

// `ref-gui -w` shows the background sessions as tiles and has no current session. Zooming in
// on a tile and clicking its model chip must open the models dialog over the grid, modal, as
// it does from a tile that is only focused.
void TestMainWindow::watchViewZoomedTileModelChipOpensModelsDialog()
{
	MainFixture f{MainFixture::Start::Watch};
	QCOMPARE(f.workspace->currentId(), QString());
	f.stub.setModels(QJsonArray{
		QJsonObject{{u"provider"_s, u"p"_s}, {u"provider_name"_s, u"Provider"_s}, {u"id"_s, u"m1"_s}, {u"name"_s, u"Model One"_s}, {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}},
		QJsonObject{{u"provider"_s, u"p"_s}, {u"provider_name"_s, u"Provider"_s}, {u"id"_s, u"m2"_s}, {u"name"_s, u"Model Two"_s}, {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}},
	});
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.workspace->config()->models().size(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(900, 600);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid);
	QQuickItem* tileB = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("sessionId").toString() == u"ses_b"_s && candidate->width() > 100.0)
			{
				tileB = candidate;
			}
		}
		return tileB != nullptr;
	}());

	// Zoom in on ses_b: the tile fills the grid and has the focus, still without a current session.
	f.workspace->zoomTile(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->zoomedId(), u"ses_b"_s);
	QCOMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QCOMPARE(f.workspace->currentId(), QString());
	QTRY_VERIFY(qFuzzyCompare(tileB->width(), tileGrid->width()) && qFuzzyCompare(tileB->height(), tileGrid->height()));
	const auto commandEnabled = [&f](const QString& id) {
		for(const QVariant& entry : f.workspace->commands()->matching(QString(), false))
		{
			const QVariantMap command = entry.toMap();
			if(command.value(u"id"_s).toString() == id)
			{
				return command.value(u"enabled"_s).toBool();
			}
		}
		return false;
	};
	QVERIFY2(commandEnabled(u"models"_s), "models command unavailable with a zoomed tile and no current session");

	// The model chip of the zoomed tile's composer opens the models dialog over the grid.
	QQuickItem* pane = findByTypePrefix(tileB, "SessionPane");
	QVERIFY(pane);
	QQuickItem* modelChip = nullptr;
	QTRY_VERIFY([&] {
		modelChip = findItem(pane, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ComposerChip_QMLTYPE")
			       && item->property("iconName").toString() == u"model"_s && item->isVisible() && item->width() > 0.0;
		});
		return modelChip != nullptr;
	}());
	const QPoint chipCenter = modelChip->mapToScene(QPointF(modelChip->width() / 2.0, modelChip->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, chipCenter);
	QTRY_COMPARE(f.workspace->dialog(), u"models"_s);
	QCOMPARE(f.workspace->dialogArgs().value(u"sessionId"_s).toString(), u"ses_b"_s);

	QQuickItem* dialogHost = findByTypePrefix(window->contentItem(), "DialogHost_QMLTYPE");
	QVERIFY(dialogHost != nullptr);
	QTRY_VERIFY(dialogHost->property("open").toBool() && dialogHost->isVisible());
	QQuickItem* modelsDlg = nullptr;
	QTRY_VERIFY([&] {
		modelsDlg = findByTypePrefix(dialogHost, "ModelsDialog_QMLTYPE");
		return modelsDlg != nullptr && modelsDlg->isVisible();
	}());
	QQuickItem* modelsList = findByTypePrefix(modelsDlg, "PickList_QMLTYPE");
	QVERIFY(modelsList != nullptr);
	QTRY_COMPARE(modelsList->property("count").toInt(), 2);
	// Modal: the page under the dialog, zoomed tile included, takes no input.
	QQuickItem* sidebar = findByTypePrefix(window->contentItem(), "Sidebar_QMLTYPE");
	QVERIFY(sidebar != nullptr && !sidebar->parentItem()->isEnabled());

	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(f.workspace->dialog().isEmpty());
	QTRY_VERIFY(!dialogHost->isVisible());
	QVERIFY(sidebar->parentItem()->isEnabled());
	QCOMPARE(f.workspace->zoomedId(), u"ses_b"_s);
	QCOMPARE(f.workspace->focusedTileId(), u"ses_b"_s);

	QVERIFY2(warningSpy.isEmpty(), "Models dialog over a zoomed watch-view tile emitted QML warnings");
}

void TestMainWindow::lightboxRendersMermaidSvgWithViewportVectorRedraw()
{
	MainFixture f;
	refgui::mermaid::MermaidService mermaidService;
	if(!mermaidService.isAvailable())
	{
		QSKIP("Mermaid bundle not available");
	}

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));

	const QString url = mermaidService.urlFor(
		u"flowchart LR\nA[Start] --> B[End]\nB --> C[Done]"_s,
		QVariantMap{{u"bg"_s, u"#111111"_s}, {u"fg"_s, u"#ffffff"_s}, {u"line"_s, u"#cccccc"_s}});
	QVERIFY(url.startsWith(u"image://mermaid/"_s));

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* chatView = nullptr;
	QTRY_VERIFY([&] {
		chatView = findByTypePrefix(window->contentItem(), "ChatView");
		return chatView != nullptr;
	}());

	const QVariantMap mermaidImage{
		{u"sourceUrl"_s, url},
		{u"name"_s, u"mermaid"_s},
		{u"mime"_s, u"image/svg+xml"_s},
		{u"size"_s, 0},
	};
	QMetaObject::invokeMethod(chatView, "imageClicked", Q_ARG(QVariant, mermaidImage));

	QQuickItem* lightbox = nullptr;
	QTRY_VERIFY([&] {
		lightbox = findByTypePrefix(window->contentItem(), "Lightbox");
		return lightbox != nullptr && lightbox->property("shown").toBool();
	}());
	QTRY_VERIFY(qFuzzyCompare(lightbox->opacity(), 1.0));
	QVERIFY(lightbox->property("isMermaidSource").toBool());

	QQuickItem* mermaidSvg = findItem(lightbox, [](QQuickItem* item) { return item->objectName() == u"lightboxMermaidSvg"_s; });
	QVERIFY(mermaidSvg);
	QTRY_VERIFY_WITH_TIMEOUT(mermaidSvg->isVisible()
	                             && mermaidSvg->property("ready").toBool()
	                             && mermaidSvg->property("rasterGeneration").toInt() >= 1
	                             && mermaidSvg->property("logicalWidth").toReal() > 0.0
	                             && mermaidSvg->property("baseWidth").toReal() > 0.0,
	                         15000);

	QQuickItem* lightboxPicture = findItem(mermaidSvg->parentItem(), [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickImage");
	});
	QVERIFY(lightboxPicture);
	QVERIFY(!lightboxPicture->isVisible());
	QVERIFY(lightboxPicture->property("source").toUrl().isEmpty());

	const int genBefore = mermaidSvg->property("rasterGeneration").toInt();
	for(int i = 0; i < 7; ++i)
	{
		QTest::keyClick(window, Qt::Key_Equal);
	}
	QTRY_VERIFY(lightbox->property("zoom").toReal() >= 4.0);
	QTRY_VERIFY(mermaidSvg->property("rasterGeneration").toInt() > genBefore);
	QVERIFY(mermaidSvg->width() <= lightbox->width());
	QVERIFY(mermaidSvg->height() <= lightbox->height());
	QQuickItem* viewport = findItem(lightbox, [](QQuickItem* item) { return item->objectName() == u"lightboxViewport"_s; });
	QQuickItem* stage = findItem(lightbox, [](QQuickItem* item) { return item->objectName() == u"lightboxStage"_s; });
	QQuickItem* zoomToolbar = findItem(lightbox, [](QQuickItem* item) { return item->objectName() == u"lightboxZoomToolbar"_s; });
	QQuickItem* captionPill = findItem(lightbox, [](QQuickItem* item) { return item->objectName() == u"lightboxCaptionPill"_s; });
	QQuickItem* closeBtn = findItem(lightbox, [](QQuickItem* item) { return item->objectName() == u"lightboxCloseButton"_s; });
	QVERIFY(viewport && stage && zoomToolbar && captionPill && closeBtn);
	QVERIFY(qFuzzyCompare(viewport->width(), lightbox->width()));
	QVERIFY(qFuzzyCompare(viewport->height(), lightbox->height()));
	QVERIFY(qFuzzyCompare(mermaidSvg->width(), lightbox->width()));
	QVERIFY(qFuzzyCompare(mermaidSvg->height(), lightbox->height()));
	QVERIFY(zoomToolbar->z() > viewport->z());
	QVERIFY(captionPill->z() > viewport->z());
	QVERIFY(closeBtn->z() > viewport->z());
	QVERIFY(mermaidSvg->property("fitMarginX").toReal() > 0.0);
	QVERIFY(mermaidSvg->property("fitBottomMargin").toReal() > mermaidSvg->property("fitTopMargin").toReal());
	QVERIFY(stage->width() > lightbox->property("fitWidth").toReal() || stage->height() > lightbox->property("fitHeight").toReal());

	QVERIFY2(warningSpy.isEmpty(), "Mermaid Lightbox vector redraw emitted QML warnings");
}

void TestMainWindow::diagramContextMenuUsesCurrentBackdrop()
{
	MainFixture f;
	refgui::mermaid::MermaidService mermaidService;
	f.workspace->settings()->setTheme(refgui::workspace::Settings::Light);

	QString markdownBody = u"```svg\n"
	                       "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 120 80\">\n"
	                       "  <rect x=\"30\" y=\"20\" width=\"60\" height=\"40\" fill=\"#325aaf\"/>\n"
	                       "</svg>\n"
	                       "```\n"_s;
	const bool testMermaid = mermaidService.isAvailable();
	if(testMermaid)
	{
		markdownBody += u"\n```mermaid\nflowchart LR\n  A[Start] --> B[End]\n```\n"_s;
	}
	const QJsonObject diagPart{{u"type"_s, u"text"_s}, {u"text"_s, markdownBody}, {u"time"_s, 2}};
	const QJsonObject diagMessage{{u"id"_s, u"a_diag"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2},
	                              {u"time_end"_s, 3}, {u"parts"_s, QJsonArray{diagPart}}};
	f.stub.setMessages(u"ses_a"_s, {diagMessage});
	f.stub.setMessages(u"ses_b"_s, {});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	f.workspace->openSession(u"ses_a"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);
	auto* chatImages = new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& sid) {
		return ws ? ws->session(sid) : nullptr;
	});
	engine.addImageProvider(u"chatimage"_s, chatImages);
	ImageExport imageExport(*f.workspace, *chatImages, mermaidService);
	engine.rootContext()->setContextProperty(u"ImageExport"_s, &imageExport);
	wireImageEvictions(*f.workspace, *chatImages);
	const auto unwire = qScopeGuard([&] { QObject::disconnect(f.workspace.get(), nullptr, chatImages->cacheHost(), nullptr); });

	QSignalSpy saveReadySpy(&imageExport, &ImageExport::saveReady);
	QSignalSpy failedSpy(&imageExport, &ImageExport::failed);
	QSignalSpy finishedSpy(&imageExport, &ImageExport::finished);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 900);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	auto* pane = findByTypePrefix(window->contentItem(), "SessionPane");
	QVERIFY(pane);
	const auto findCodeCard = [&](const QString& lang) {
		return findItem(pane, [&lang](QQuickItem* item) {
			return item->isVisible() && QByteArray(item->metaObject()->className()).startsWith("CodeCard")
			       && item->property("normalizedLanguage").toString() == lang;
		});
	};
	const auto findOpenMenu = [&]() -> QObject* {
		const QList<QObject*> menus = window->findChildren<QObject*>(u"imageActionsMenu"_s);
		for(QObject* candidate : menus)
		{
			if(candidate->property("opened").toBool())
			{
				return candidate;
			}
		}
		return nullptr;
	};
	const auto menuEntryTexts = [](QObject* menuObj) {
		QStringList labels;
		const QVariant rawEntries = menuObj->property("entries");
		const QVariantList entries = rawEntries.canConvert<QJSValue>()
		                                 ? rawEntries.value<QJSValue>().toVariant().toList()
		                                 : rawEntries.toList();
		for(const QVariant& entry : entries)
		{
			labels.append(entry.toMap().value(u"text"_s).toString());
		}
		return labels;
	};
	const auto lightboxExportSource = [](QQuickItem* box) {
		QVariant result;
		if(!QMetaObject::invokeMethod(box, "currentExportSource", Q_RETURN_ARG(QVariant, result)))
		{
			return QVariantMap{};
		}
		return result.canConvert<QJSValue>() ? result.value<QJSValue>().toVariant().toMap() : result.toMap();
	};
	const auto readAllFile = [](const QString& path) {
		QFile file(path);
		if(!file.open(QIODevice::ReadOnly))
		{
			return QByteArray{};
		}
		return file.readAll();
	};
	const QStringList expectedDiagramMenu{u"Copy image"_s, u"Save as PNG…"_s, u"Save as SVG…"_s};

	QQuickItem* svgCard = nullptr;
	QQuickItem* svgContainer = nullptr;
	QTRY_VERIFY([&] {
		svgCard = findCodeCard(u"svg"_s);
		svgContainer = svgCard ? findItem(svgCard, [](QQuickItem* item) { return item->objectName() == u"codeCardDiagramContainer"_s; }) : nullptr;
		return svgContainer && svgContainer->isVisible() && svgContainer->property("ready").toBool()
		       && svgContainer->width() > 4.0 && svgContainer->height() > 4.0;
	}());
	QVERIFY(!svgCard->property("svgUseDarkBackdrop").toBool());
	QCOMPARE(svgCard->property("svgBackdropColor").value<QColor>(), QColor(u"#fafaf9"_s));

	// 1. Right-click on static SVG CodeCard opens 3-entry diagram menu without opening Lightbox.
	const QPoint svgCenter = svgContainer->mapToScene(svgContainer->boundingRect().center()).toPoint();
	QTest::mouseClick(window, Qt::RightButton, Qt::NoModifier, svgCenter);
	QObject* openMenu = nullptr;
	QTRY_VERIFY((openMenu = findOpenMenu()) != nullptr);
	QCOMPARE(menuEntryTexts(openMenu), expectedDiagramMenu);
	QVERIFY(!pane->property("lightboxShowing").toBool());
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!openMenu->property("opened").toBool());

	// 2. Open Lightbox on light-backdrop SVG; verify Esc closes context menu before Lightbox and 2x PNG + safe SVG export.
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, svgCenter);
	QQuickItem* lightbox = nullptr;
	QQuickItem* mermaidSvg = nullptr;
	QQuickItem* stage = nullptr;
	QTRY_VERIFY([&] {
		lightbox = findByTypePrefix(pane, "Lightbox");
		mermaidSvg = lightbox ? findItem(lightbox, [](QQuickItem* item) { return item->objectName() == u"lightboxMermaidSvg"_s; }) : nullptr;
		stage = lightbox ? findItem(lightbox, [](QQuickItem* item) { return item->objectName() == u"lightboxStage"_s; }) : nullptr;
		return lightbox && lightbox->property("shown").toBool() && qFuzzyCompare(lightbox->opacity(), 1.0)
		       && mermaidSvg && mermaidSvg->property("ready").toBool() && stage && stage->width() > 4.0 && stage->height() > 4.0;
	}());
	QVERIFY(lightbox->property("hasSvgBackdrop").toBool());
	QCOMPARE(lightbox->property("svgBackdropColor").value<QColor>(), QColor(u"#fafaf9"_s));

	QTest::mouseClick(window, Qt::RightButton, Qt::NoModifier, stage->mapToScene(stage->boundingRect().center()).toPoint());
	openMenu = nullptr;
	QTRY_VERIFY((openMenu = findOpenMenu()) != nullptr);
	QCOMPARE(menuEntryTexts(openMenu), expectedDiagramMenu);
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!openMenu->property("opened").toBool());
	QVERIFY(lightbox->property("shown").toBool());
	QTRY_VERIFY(lightbox->hasActiveFocus());

	QTemporaryDir exportDir;
	QVERIFY(exportDir.isValid());
	const QVariantMap lightSource = lightboxExportSource(lightbox);
	QCOMPARE(QColor(lightSource.value(u"background"_s).toString()), QColor(u"#fafaf9"_s));

	imageExport.prepare(lightbox, lightSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 1);
	QCOMPARE(saveReadySpy.last().at(2).toStringList(), (QStringList{u"PNG image (*.png)"_s, u"SVG image (*.svg)"_s}));
	imageExport.save(lightbox, QUrl::fromLocalFile(exportDir.filePath(u"bad.jpg"_s)), 0);
	QTRY_COMPARE(failedSpy.count(), 1);
	QCOMPARE(failedSpy.last().at(1).toString(), u"extension_mismatch"_s);

	imageExport.prepare(lightbox, lightSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 2);
	const QString lightBase = exportDir.filePath(u"svg_light"_s);
	imageExport.save(lightbox, QUrl::fromLocalFile(lightBase), 0);
	QTRY_COMPARE(finishedSpy.count(), 1);
	const QImage lightPng(lightBase + u".png"_s);
	QVERIFY(!lightPng.isNull());
	QCOMPARE(lightPng.size(), QSize(240, 160));
	QCOMPARE(lightPng.pixelColor(4, 4), QColor(u"#fafaf9"_s));
	QCOMPARE(lightPng.pixelColor(120, 80), QColor(u"#325aaf"_s));

	QVariantMap svgPref = lightSource;
	svgPref.insert(u"preferredFormat"_s, u"svg"_s);
	imageExport.prepare(lightbox, svgPref, true);
	QTRY_COMPARE(saveReadySpy.count(), 3);
	QCOMPARE(saveReadySpy.last().at(2).toStringList(), (QStringList{u"SVG image (*.svg)"_s, u"PNG image (*.png)"_s}));
	const QString svgPath = exportDir.filePath(u"svg_safe.svg"_s);
	imageExport.save(lightbox, QUrl::fromLocalFile(svgPath), 0);
	QTRY_COMPARE(finishedSpy.count(), 2);
	const QByteArray safeSvgBytes = readAllFile(svgPath);
	QVERIFY(safeSvgBytes.contains("<svg") && safeSvgBytes.contains("#325aaf"));
	QVERIFY(!safeSvgBytes.contains("<script") && !safeSvgBytes.contains("javascript:") && !safeSvgBytes.contains("onload"));

	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!lightbox->property("shown").toBool());

	// 3. Toggle SVG backdrop to dark and verify Lightbox export composites the dark backdrop (#16171a).
	QQuickItem* backdropBtn = findItem(svgCard, [](QQuickItem* item) { return item->objectName() == u"svgBackdropButton"_s; });
	QVERIFY(backdropBtn && backdropBtn->isVisible());
	QVERIFY(QMetaObject::invokeMethod(backdropBtn, "clicked"));
	QTRY_VERIFY(svgCard->property("svgUseDarkBackdrop").toBool());
	QCOMPARE(svgCard->property("svgBackdropColor").value<QColor>(), QColor(u"#16171a"_s));

	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, svgContainer->mapToScene(svgContainer->boundingRect().center()).toPoint());
	QTRY_VERIFY(lightbox->property("shown").toBool() && qFuzzyCompare(lightbox->opacity(), 1.0) && mermaidSvg->property("ready").toBool());
	QCOMPARE(lightbox->property("svgBackdropColor").value<QColor>(), QColor(u"#16171a"_s));
	const QVariantMap darkSource = lightboxExportSource(lightbox);
	QCOMPARE(QColor(darkSource.value(u"background"_s).toString()), QColor(u"#16171a"_s));
	imageExport.prepare(lightbox, darkSource, true);
	QTRY_COMPARE(saveReadySpy.count(), 4);
	const QString darkPngPath = exportDir.filePath(u"svg_dark.png"_s);
	imageExport.save(lightbox, QUrl::fromLocalFile(darkPngPath), 0);
	QTRY_COMPARE(finishedSpy.count(), 3);
	const QImage darkPng(darkPngPath);
	QVERIFY(!darkPng.isNull());
	QCOMPARE(darkPng.size(), QSize(240, 160));
	QCOMPARE(darkPng.pixelColor(4, 4), QColor(u"#16171a"_s));
	QCOMPARE(darkPng.pixelColor(120, 80), QColor(u"#325aaf"_s));
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!lightbox->property("shown").toBool());

	// 4. When Mermaid bundle is embedded, verify Mermaid CodeCard & Lightbox context menu + PNG/SVG export too.
	if(testMermaid)
	{
		QQuickItem* mermaidCard = nullptr;
		QQuickItem* mermaidContainer = nullptr;
		QTRY_VERIFY_WITH_TIMEOUT([&] {
			mermaidCard = findCodeCard(u"mermaid"_s);
			mermaidContainer = mermaidCard ? findItem(mermaidCard, [](QQuickItem* item) { return item->objectName() == u"codeCardDiagramContainer"_s; }) : nullptr;
			return mermaidContainer && mermaidContainer->isVisible() && mermaidContainer->property("ready").toBool()
			       && mermaidContainer->width() > 4.0 && mermaidContainer->height() > 4.0;
		}(), 15000);
		const QPoint mermaidCenter = mermaidContainer->mapToScene(mermaidContainer->boundingRect().center()).toPoint();
		QTest::mouseClick(window, Qt::RightButton, Qt::NoModifier, mermaidCenter);
		openMenu = nullptr;
		QTRY_VERIFY((openMenu = findOpenMenu()) != nullptr);
		QCOMPARE(menuEntryTexts(openMenu), expectedDiagramMenu);
		QVERIFY(!pane->property("lightboxShowing").toBool());
		QTest::keyClick(window, Qt::Key_Escape);
		QTRY_VERIFY(!openMenu->property("opened").toBool());

		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, mermaidCenter);
		QTRY_VERIFY_WITH_TIMEOUT(lightbox->property("shown").toBool() && qFuzzyCompare(lightbox->opacity(), 1.0)
		                             && mermaidSvg->property("ready").toBool() && !lightboxExportSource(lightbox).isEmpty(),
		                         15000);
		const QVariantMap mermaidSource = lightboxExportSource(lightbox);
		const QColor expectedMermaidBg(mermaidSource.value(u"background"_s).toString());
		QVERIFY(expectedMermaidBg.isValid());
		imageExport.prepare(lightbox, mermaidSource, true);
		QTRY_COMPARE_WITH_TIMEOUT(saveReadySpy.count(), 5, 15000);
		const QString mermaidPngPath = exportDir.filePath(u"mermaid_out.png"_s);
		imageExport.save(lightbox, QUrl::fromLocalFile(mermaidPngPath), 0);
		QTRY_COMPARE_WITH_TIMEOUT(finishedSpy.count(), 4, 15000);
		const QImage mermaidPng(mermaidPngPath);
		QVERIFY(!mermaidPng.isNull() && mermaidPng.width() > 0 && mermaidPng.height() > 0);
		QCOMPARE(mermaidPng.pixelColor(0, 0), expectedMermaidBg);

		QVariantMap mermaidSvgPref = mermaidSource;
		mermaidSvgPref.insert(u"preferredFormat"_s, u"svg"_s);
		imageExport.prepare(lightbox, mermaidSvgPref, true);
		QTRY_COMPARE_WITH_TIMEOUT(saveReadySpy.count(), 6, 15000);
		const QString mermaidSvgPath = exportDir.filePath(u"mermaid_safe.svg"_s);
		imageExport.save(lightbox, QUrl::fromLocalFile(mermaidSvgPath), 0);
		QTRY_COMPARE_WITH_TIMEOUT(finishedSpy.count(), 5, 15000);
		const QByteArray safeMermaidBytes = readAllFile(mermaidSvgPath);
		QVERIFY(safeMermaidBytes.contains("<svg"));
		QVERIFY(!safeMermaidBytes.contains("<script") && !safeMermaidBytes.contains("javascript:") && !safeMermaidBytes.contains("<foreignObject"));
		QTest::keyClick(window, Qt::Key_Escape);
		QTRY_VERIFY(!lightbox->property("shown").toBool());
	}

	QVERIFY2(warningSpy.isEmpty(), "Diagram context menu and export emitted QML warnings");
}

void TestMainWindow::sidebarHistoryTouchpadActivatesScrollBarAndRefreshKeepsScrollPosition()
{
	MainFixture f;
	for(int i = 0; i < 100; ++i)
	{
		const QString id = u"hist_%1"_s.arg(i, 3, 10, u'0');
		f.stub.addHistory(id, sessionInfoJson(id, {.title = u"History %1"_s.arg(i), .cwd = u"/work"_s, .createdAt = 1000 + i, .live = false}));
	}
	f.workspace->refreshHistory();
	QTRY_COMPARE(f.workspace->history()->rowCount(), 100);
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* historyList = nullptr;
	QQuickItem* historyScrollBar = nullptr;
	QQuickItem* historyScroller = nullptr;
	QTRY_VERIFY([&] {
		historyList = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"historyList"_s; });
		if(historyList == nullptr)
		{
			return false;
		}
		historyScrollBar = findItem(historyList, [](QQuickItem* item) { return item->objectName() == u"historyScrollBar"_s; });
		historyScroller = findItem(historyList, [](QQuickItem* item) { return item->metaObject()->indexOfProperty("coasting") >= 0; });
		return historyScrollBar != nullptr && historyScroller != nullptr
		       && historyList->isVisible()
		       && historyList->width() > 20.0
		       && historyList->height() > 50.0
		       && historyList->property("contentHeight").toReal() > historyList->height() + 500.0
		       && historyScrollBar->property("size").toReal() < 1.0;
	}());

	QVERIFY(!historyScrollBar->property("hovered").toBool());
	QVERIFY(!historyScrollBar->property("handleShown").toBool());
	QVERIFY(historyList->property("atTop").toBool());

	const QPointF listCenter = historyList->mapToScene(QPointF(historyList->width() / 2.0, historyList->height() / 2.0));
	const QPointF listGlobal = window->mapToGlobal(listCenter);
	QWheelEvent scrollBegin(listCenter, listGlobal, QPoint(0, 0), QPoint(0, 0),
	                        Qt::NoButton, Qt::NoModifier, Qt::ScrollBegin, false);
	QCoreApplication::sendEvent(window, &scrollBegin);
	for(int step = 0; step < 12; ++step)
	{
		QWheelEvent scrollUpdate(listCenter, listGlobal, QPoint(0, -200), QPoint(0, -400),
		                         Qt::NoButton, Qt::NoModifier, Qt::ScrollUpdate, false);
		QCoreApplication::sendEvent(window, &scrollUpdate);
	}
	QVERIFY(historyScrollBar->property("scrollActive").toBool());
	QVERIFY(historyScrollBar->property("handleShown").toBool());
	QWheelEvent scrollEnd(listCenter, listGlobal, QPoint(0, 0), QPoint(0, 0),
	                      Qt::NoButton, Qt::NoModifier, Qt::ScrollEnd, false);
	QCoreApplication::sendEvent(window, &scrollEnd);

	QTRY_VERIFY(!historyScroller->property("coasting").toBool());
	QVERIFY(historyList->property("contentY").toReal() > 2200.0);
	QVERIFY(!historyList->property("atTop").toBool());
	QTRY_VERIFY(f.workspace->history()->cachedPageCount() >= 2);
	const qreal yBeforeRefresh = historyList->property("contentY").toReal();

	// Background refresh with unchanged page 0 structure must keep the user's scroll position.
	QSignalSpy dataChangedSpy(f.workspace->history(), &QAbstractItemModel::dataChanged);
	f.stub.addHistory(u"hist_099"_s, sessionInfoJson(u"hist_099"_s, {.title = u"History 99 refreshed"_s, .cwd = u"/work"_s, .createdAt = 1099, .live = false}));
	f.workspace->refreshHistory();
	QTRY_VERIFY(!dataChangedSpy.isEmpty());
	QTest::qWait(50);
	QVERIFY(qAbs(historyList->property("contentY").toReal() - yBeforeRefresh) < 1.0);

	// Background refresh inserting a new top session must grow smoothly without collapsing contentY back to page 0.
	f.stub.addHistory(u"hist_100"_s, sessionInfoJson(u"hist_100"_s, {.title = u"History 100 new"_s, .cwd = u"/work"_s, .createdAt = 2000, .live = false}));
	f.workspace->refreshHistory();
	QTRY_COMPARE(f.workspace->history()->rowCount(), 101);
	QTest::qWait(50);
	QVERIFY(qAbs(historyList->property("contentY").toReal() - yBeforeRefresh) < 1.0);

	QVERIFY2(warningSpy.isEmpty(), "Sidebar history touchpad scroll and refresh emitted QML warnings");
}

void TestMainWindow::delayedToolButtonsAndComposerEscPriorityWorkCleanly()
{
	MainFixture f;
	const QJsonObject delayedPart{{u"type"_s, u"tool"_s},
	                              {u"call_id"_s, u"call_delay_mw"_s},
	                              {u"name"_s, u"bash"_s},
	                              {u"input"_s, QJsonObject{{u"command"_s, u"sleep 5"_s}}},
	                              {u"state"_s, u"delayed"_s},
	                              {u"run_at"_s, 9999999999999LL}};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"m_delay"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 100}, {u"parts"_s, QJsonArray{delayedPart}}}}}}});
	QTRY_VERIFY(f.workspace->current()->lastToolDelayed());
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* runNowBtn = nullptr;
	QQuickItem* cancelBtn = nullptr;
	QTRY_VERIFY([&] {
		runNowBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"toolDelayRunNowButton"_s; });
		cancelBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"toolDelayCancelButton"_s; });
		if(!runNowBtn || !cancelBtn || !runNowBtn->isVisible() || !cancelBtn->isVisible())
		{
			return false;
		}
		if(runNowBtn->width() <= 0 || runNowBtn->height() <= 0)
		{
			return false;
		}
		QQuickItem* composer = findByTypePrefix(window->contentItem(), "Composer");
		const qreal bottomLimit = composer ? composer->mapToScene(QPointF(0, 0)).y() : window->height();
		const QPointF pt = runNowBtn->mapToScene(QPointF(runNowBtn->width() / 2.0, runNowBtn->height() / 2.0));
		return pt.y() > 0 && pt.y() < bottomLimit;
	}());
	const QPoint runNowPt = runNowBtn->mapToScene(QPointF(runNowBtn->width() / 2.0, runNowBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, runNowPt);
	const auto findRequests = [&](const QString& op) {
		QList<QJsonObject> out;
		for(const QJsonObject& req : f.fake.requests())
		{
			if(req.value(u"op"_s).toString() == op)
			{
				out.append(req);
			}
		}
		return out;
	};
	QTRY_COMPARE(findRequests(u"run_tool_now"_s).size(), 1);
	QCOMPARE(findRequests(u"run_tool_now"_s).first().value(u"call_id"_s).toString(), u"call_delay_mw"_s);

	// Esc exits shellMode in Composer before denying a pending permission request.
	const QJsonObject permPart{{u"type"_s, u"tool"_s}, {u"call_id"_s, u"call_perm_mw"_s}, {u"name"_s, u"edit"_s}, {u"input"_s, QJsonObject()}, {u"state"_s, u"awaiting_permission"_s}};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"m_perm"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 11}, {u"parts"_s, QJsonArray{permPart}}}}}}});
	QTRY_COMPARE(f.workspace->current()->permissionCount(), 1);
	QQuickItem* composerItem = findByTypePrefix(window->contentItem(), "Composer");
	QVERIFY(composerItem);
	QMetaObject::invokeMethod(composerItem, "focusInput");
	auto* composerModel = f.workspace->current()->composer();
	composerModel->edit(u"!"_s, 1);
	QVERIFY(composerModel->shellMode());
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!composerModel->shellMode());
	QCOMPARE(findRequests(u"permission_reply"_s).size(), 0);

	// A second Esc with no popup or shellMode immediately denies the permission request.
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_COMPARE(findRequests(u"permission_reply"_s).size(), 1);
	QVERIFY(!findRequests(u"permission_reply"_s).first().value(u"allow"_s).toBool());
	QCOMPARE(findRequests(u"permission_reply"_s).first().value(u"call_id"_s).toString(), u"call_perm_mw"_s);
	QVERIFY2(warningSpy.isEmpty(), "Delayed tool buttons and composer Esc priority emitted QML warnings");
}

void TestMainWindow::mathBlockRendersFormulaAndTogglesSource()
{
	MainFixture f;
	refgui::math::MathService mathService;
	if(!mathService.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	f.stub.setMessages(u"ses_b"_s, QJsonArray{
		QJsonObject{{u"id"_s, u"u1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Show math"_s}, {u"time"_s, 1}}}}},
		QJsonObject{{u"id"_s, u"a1"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2}, {u"time_end"_s, 3},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"$$E=mc^2$$\n\n$$\\frac{1$$"_s}, {u"time"_s, 2}}}}},
	});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->sessionId() == u"ses_b"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"math"_s, new refgui::math::MathImageProvider(&mathService));
	engine.rootContext()->setContextProperty(u"MathRenderer"_s, &mathService);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* validBlock = nullptr;
	QQuickItem* invalidBlock = nullptr;
	QTRY_VERIFY([&] {
		validBlock = nullptr;
		invalidBlock = nullptr;
		findItem(window->contentItem(), [&](QQuickItem* item) {
			if(QByteArray(item->metaObject()->className()).startsWith("MathBlock_QMLTYPE"))
			{
				const QString content = item->property("content").toString();
				if(content == u"E=mc^2"_s)
				{
					validBlock = item;
				}
				else if(content == u"\\frac{1"_s)
				{
					invalidBlock = item;
				}
			}
			return false;
		});
		return validBlock != nullptr && invalidBlock != nullptr;
	}());

	QQuickItem* formulaImage = findItem(validBlock, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickImage");
	});
	QVERIFY(formulaImage);
	constexpr int ReadyImageStatus = 1; // QQuickImageBase::Ready
	QQuickItem* mathCard = findByTypePrefix(validBlock, "MathCard_QMLTYPE");
	QVERIFY(mathCard);
	QCOMPARE(mathCard->property("color").value<QColor>(), QColor(Qt::transparent));
	QTRY_VERIFY_WITH_TIMEOUT(validBlock->property("showFormula").toBool()
	                             && validBlock->property("mathError").toString().isEmpty()
	                             && formulaImage->isVisible()
	                             && formulaImage->property("status").toInt() == ReadyImageStatus
	                             && formulaImage->property("implicitWidth").toReal() > 0.0
	                             && formulaImage->property("implicitHeight").toReal() > 0.0,
	                         15000);
	QTRY_VERIFY_WITH_TIMEOUT(!invalidBlock->property("mathError").toString().isEmpty(), 15000);
	QVERIFY(!invalidBlock->property("showFormula").toBool());
	QQuickItem* invalidSourceEdit = findItem(invalidBlock, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickTextEdit");
	});
	QVERIFY(invalidSourceEdit);
	QVERIFY(invalidSourceEdit->isVisible());

	QQuickItem* sourceBtn = findItem(validBlock, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("TextButton_QMLTYPE")
		       && item->property("text").toString() == u"Source"_s;
	});
	QQuickItem* formulaBtn = findItem(validBlock, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("TextButton_QMLTYPE")
		       && item->property("text").toString() == u"Formula"_s;
	});
	QQuickItem* validSourceEdit = findItem(validBlock, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickTextEdit");
	});
	QVERIFY(sourceBtn);
	QVERIFY(formulaBtn);
	QVERIFY(validSourceEdit);

	const QPoint sourceBtnPt = sourceBtn->mapToScene(QPointF(sourceBtn->width() / 2.0, sourceBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(window, sourceBtnPt);
	QTRY_VERIFY(sourceBtn->isVisible() && sourceBtn->width() > 0.0 && sourceBtn->height() > 0.0);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, sourceBtnPt);
	QTRY_VERIFY(validBlock->property("showSource").toBool());
	QVERIFY(!validBlock->property("showFormula").toBool());
	QVERIFY(mathCard->property("color").value<QColor>() != QColor(Qt::transparent));
	QVERIFY(validSourceEdit->isVisible());
	QCOMPARE(validSourceEdit->property("text").toString(), u"E=mc^2"_s);

	QTRY_VERIFY(formulaBtn->isVisible());
	const QPoint formulaBtnPt = formulaBtn->mapToScene(QPointF(formulaBtn->width() / 2.0, formulaBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, formulaBtnPt);
	QTRY_VERIFY(!validBlock->property("showSource").toBool());
	QVERIFY(validBlock->property("showFormula").toBool());
	QCOMPARE(mathCard->property("color").value<QColor>(), QColor(Qt::transparent));
	QVERIFY(formulaImage->isVisible());
	// Only the intentional invalid formula block may emit a QQuickImage load-error warning.
	for(const QVariantList& entry : warningSpy)
	{
		const auto warnings = entry.at(0).value<QList<QQmlError>>();
		for(const QQmlError& err : warnings)
		{
			const QString msg = err.toString();
			QVERIFY2(msg.contains(u"MathCard.qml"_s) && msg.contains(u"Missing close brace"_s),
			         qPrintable(u"Unexpected QML warning: %1"_s.arg(msg)));
		}
	}
}

void TestMainWindow::customProviderModelBooleanSwitchesAndResetOperateByRealMouseClicks()
{
	MainFixture f;
	f.stub.setConfigRawText(u"{\n  \"$name\": \"test\"\n}\n"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	const auto centerOf = [](QQuickItem* item) -> QPoint {
		return item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint();
	};
	const auto scrollIntoView = [window](QQuickItem* scroller, QQuickItem* target) {
		QQuickItem* contentItem = scroller->property("contentItem").value<QQuickItem*>();
		QVERIFY(contentItem);
		QTRY_VERIFY(target->isVisible() && target->width() > 0.0 && target->height() > 0.0
		            && target->mapToItem(contentItem, QPointF(0.0, 0.0)).x() + target->width() <= scroller->width() + 1.0
		            && scroller->property("contentHeight").toReal() + 1.0
		                   >= target->mapToItem(contentItem, QPointF(0.0, 0.0)).y() + target->height());
		const QPointF inContent = target->mapToItem(contentItem, QPointF(0.0, 0.0));
		const qreal viewH = scroller->height();
		const qreal maxY = std::max(0.0, scroller->property("contentHeight").toReal() - viewH);
		scroller->setProperty("contentY", std::clamp(inContent.y() - viewH / 2.0 + target->height() / 2.0, 0.0, maxY));
		QCoreApplication::processEvents();
		const QPointF targetCenter = target->mapToScene(QPointF(target->width() / 2.0, target->height() / 2.0));
		const QPointF scrollerTopLeft = scroller->mapToScene(QPointF(0.0, 0.0));
		const qreal scrollerTop = scrollerTopLeft.y();
		const qreal scrollerBottom = scrollerTop + viewH;
		const qreal scrollerLeft = scrollerTopLeft.x();
		const qreal scrollerRight = scrollerLeft + scroller->width();
		QVERIFY(targetCenter.x() > scrollerLeft && targetCenter.x() < scrollerRight);
		QVERIFY(targetCenter.y() > scrollerTop && targetCenter.y() < scrollerBottom);
		QVERIFY(targetCenter.x() >= 0.0 && targetCenter.x() < window->width());
		QVERIFY(targetCenter.y() >= 0.0 && targetCenter.y() < window->height());
	};

	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	QQuickItem* panel = findByName(configDialog, u"configDialogPanel"_s);
	QVERIFY(panel);
	QTRY_VERIFY(panel->property("shown").toBool() && qFuzzyCompare(panel->scale(), 1.0));
	QCOMPARE(f.workspace->configEditor()->valueAt({u"$name"_s}).toString(), u"test"_s);
	QQuickItem* scroller = findByTypePrefix(configDialog, "QQuickFlickable");
	QVERIFY(scroller);
	const auto waitFormRow = [scroller](QQuickItem* control) {
		QQuickItem* contentItem = scroller->property("contentItem").value<QQuickItem*>();
		QVERIFY(contentItem);
		QQuickItem* slot = control ? control->parentItem() : nullptr;
		QQuickItem* formRow = slot ? slot->parentItem() : nullptr;
		QVERIFY(formRow);
		QTRY_VERIFY(formRow->isVisible() && formRow->y() > 0.0 && formRow->height() > 0.0
		            && scroller->property("contentHeight").toReal()
		                   >= formRow->mapToItem(contentItem, QPointF(0.0, 0.0)).y() + formRow->height());
	};

	// Switch to Providers category and add custom provider "1".
	QMetaObject::invokeMethod(configDialog, "selectCategory", Q_ARG(QVariant, u"providers"_s));
	QCoreApplication::processEvents();
	QQuickItem* provSection = findByName(configDialog, u"configProvidersSection"_s);
	QVERIFY(provSection);

	QQuickItem* toggleCustomBtn = findByName(provSection, u"toggleCustomProviderButton"_s);
	QVERIFY(toggleCustomBtn);
	scrollIntoView(scroller, toggleCustomBtn);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, centerOf(toggleCustomBtn));

	QQuickItem* customIdField = findByName(provSection, u"customProviderIdField"_s);
	QQuickItem* confirmCustomBtn = findByName(provSection, u"confirmCustomProviderButton"_s);
	QVERIFY(customIdField && confirmCustomBtn);
	QQuickItem* customRow = customIdField->parentItem();
	QVERIFY(customRow);
	QTRY_VERIFY(customRow->isVisible() && customRow->y() > 0.0 && customIdField->isVisible() && confirmCustomBtn->isVisible()
	            && confirmCustomBtn->mapToItem(provSection, QPointF(0.0, 0.0)).y()
	                   > toggleCustomBtn->mapToItem(provSection, QPointF(0.0, 0.0)).y());
	scrollIntoView(scroller, customIdField);
	auto* customIdInput = qobject_cast<QQuickItem*>(customIdField->property("inputItem").value<QObject*>());
	QVERIFY(customIdInput);
	customIdInput->forceActiveFocus();
	QTRY_VERIFY(customIdInput->hasActiveFocus());
	QTest::keyClick(window, Qt::Key_1);
	QCOMPARE(customIdField->property("text").toString(), u"1"_s);
	scrollIntoView(scroller, confirmCustomBtn);
	const QPoint confirmPos = centerOf(confirmCustomBtn);
	QTest::mouseMove(window, confirmPos);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, confirmPos);
	QTRY_VERIFY2(f.workspace->configEditor()->contains({u"provider"_s, u"1"_s}),
	             qPrintable(u"showingCustomInput=%1 text=%2 error=%3 btn=(%4,%5 %6x%7) raw=%8"_s
	                            .arg(provSection->property("showingCustomInput").toBool())
	                            .arg(customIdField->property("text").toString())
	                            .arg(customIdField->property("errorText").toString())
	                            .arg(confirmPos.x())
	                            .arg(confirmPos.y())
	                            .arg(confirmCustomBtn->width())
	                            .arg(confirmCustomBtn->height())
	                            .arg(f.workspace->configEditor()->rawText())));

	// Add model "2" under custom provider "1".
	QQuickItem* newModelField = nullptr;
	QQuickItem* addModelBtn = nullptr;
	QTRY_VERIFY([&] {
		newModelField = findByName(provSection, u"newModelField_1"_s);
		addModelBtn = findByName(provSection, u"addModelButton_1"_s);
		return newModelField != nullptr && addModelBtn != nullptr && newModelField->isVisible() && addModelBtn->isVisible()
		       && newModelField->parentItem() != nullptr && newModelField->parentItem()->y() > 0.0;
	}());
	scrollIntoView(scroller, newModelField);
	auto* newModelInput = qobject_cast<QQuickItem*>(newModelField->property("inputItem").value<QObject*>());
	QVERIFY(newModelInput);
	newModelInput->forceActiveFocus();
	QTRY_VERIFY(newModelInput->hasActiveFocus());
	QTest::keyClick(window, Qt::Key_2);
	QCOMPARE(newModelField->property("text").toString(), u"2"_s);
	scrollIntoView(scroller, addModelBtn);
	const QPoint addModelPos = centerOf(addModelBtn);
	QTest::mouseMove(window, addModelPos);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, addModelPos);
	QTRY_VERIFY(f.workspace->configEditor()->contains({u"provider"_s, u"1"_s, u"models"_s, u"2"_s}));

	// Exercise modelAttachmentSwitch_1_2 (false -> true -> false) and modelAttachmentRow_1_2_reset via real mouse clicks.
	QQuickItem* attachSwitch = nullptr;
	QQuickItem* attachReset = nullptr;
	QTRY_VERIFY([&] {
		attachSwitch = findByName(provSection, u"modelAttachmentSwitch_1_2"_s);
		attachReset = findByName(provSection, u"modelAttachmentRow_1_2_reset"_s);
		return attachSwitch != nullptr && attachReset != nullptr;
	}());
	waitFormRow(attachSwitch);
	QVERIFY(!attachSwitch->property("checked").toBool());
	QVERIFY(!attachReset->isVisible());
	QVERIFY(!f.workspace->configEditor()->contains({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"attachment"_s}));

	scrollIntoView(scroller, attachSwitch);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, centerOf(attachSwitch));
	QTRY_VERIFY(attachSwitch->property("checked").toBool());
	QVERIFY(f.workspace->configEditor()->boolAt({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"attachment"_s}, false));
	QTRY_VERIFY(attachReset->isVisible());

	scrollIntoView(scroller, attachSwitch);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, centerOf(attachSwitch));
	QTRY_VERIFY(!attachSwitch->property("checked").toBool());
	QVERIFY(f.workspace->configEditor()->contains({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"attachment"_s}));
	QVERIFY(!f.workspace->configEditor()->boolAt({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"attachment"_s}, true));
	QTRY_VERIFY(attachReset->isVisible());

	scrollIntoView(scroller, attachReset);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, centerOf(attachReset));
	QTRY_VERIFY(!f.workspace->configEditor()->contains({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"attachment"_s}));
	QTRY_VERIFY(!attachSwitch->property("checked").toBool());
	QTRY_VERIFY(!attachReset->isVisible());

	// Repeat full click cycle for modelReasoningSwitch_1_2 and modelReasoningRow_1_2_reset.
	QQuickItem* reasonSwitch = findByName(provSection, u"modelReasoningSwitch_1_2"_s);
	QQuickItem* reasonReset = findByName(provSection, u"modelReasoningRow_1_2_reset"_s);
	QVERIFY(reasonSwitch && reasonReset);
	waitFormRow(reasonSwitch);
	QVERIFY(!reasonSwitch->property("checked").toBool());
	QVERIFY(!reasonReset->isVisible());
	QVERIFY(!f.workspace->configEditor()->contains({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"reasoning"_s}));

	scrollIntoView(scroller, reasonSwitch);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, centerOf(reasonSwitch));
	QTRY_VERIFY(reasonSwitch->property("checked").toBool());
	QVERIFY(f.workspace->configEditor()->boolAt({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"reasoning"_s}, false));
	QTRY_VERIFY(reasonReset->isVisible());

	scrollIntoView(scroller, reasonSwitch);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, centerOf(reasonSwitch));
	QTRY_VERIFY(!reasonSwitch->property("checked").toBool());
	QVERIFY(f.workspace->configEditor()->contains({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"reasoning"_s}));
	QVERIFY(!f.workspace->configEditor()->boolAt({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"reasoning"_s}, true));
	QTRY_VERIFY(reasonReset->isVisible());

	scrollIntoView(scroller, reasonReset);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, centerOf(reasonReset));
	QTRY_VERIFY(!f.workspace->configEditor()->contains({u"provider"_s, u"1"_s, u"models"_s, u"2"_s, u"reasoning"_s}));
	QTRY_VERIFY(!reasonSwitch->property("checked").toBool());
	QTRY_VERIFY(!reasonReset->isVisible());

	QVERIFY2(warningSpy.isEmpty(), "Custom provider model switch and reset clicks emitted QML warnings");
}

void TestMainWindow::inlineMathRendersSvgAndFallsBackOnErrorAndThemeSwitch()
{
	MainFixture f;
	refgui::math::MathService mathService;
	if(!mathService.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}
	f.workspace->settings()->setTheme(u"light"_s);

	f.stub.setMessages(u"ses_b"_s, QJsonArray{
		QJsonObject{{u"id"_s, u"u1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Inline math"_s}, {u"time"_s, 1}}}}},
		QJsonObject{{u"id"_s, u"a1"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2}, {u"time_end"_s, 3},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s},
		                                               {u"text"_s, u"Valid $E=mc^2$ and \\(\\alpha + \\beta\\) and invalid $\\frac{1$."_s},
		                                               {u"time"_s, 2}}}}},
	});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->sessionId() == u"ses_b"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"math"_s, new refgui::math::MathImageProvider(&mathService));
	engine.rootContext()->setContextProperty(u"MathRenderer"_s, &mathService);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* markdownBlock = nullptr;
	QTRY_VERIFY([&] {
		markdownBlock = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("MarkdownBlock_QMLTYPE")
			       && item->property("content").toString().contains(u"$E=mc^2$"_s);
		});
		return markdownBlock != nullptr;
	}());
	QQuickItem* prose = findItem(markdownBlock, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE");
	});
	QVERIFY(prose);
	auto* docWrapper = prose->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(docWrapper && docWrapper->textDocument());
	QTextDocument* doc = docWrapper->textDocument();

	const auto collectImages = [doc]() {
		QList<QTextImageFormat> list;
		for(QTextBlock block = doc->begin(); block.isValid(); block = block.next())
		{
			for(auto it = block.begin(); !it.atEnd(); ++it)
			{
				if(it.fragment().charFormat().isImageFormat())
				{
					list.append(it.fragment().charFormat().toImageFormat());
				}
			}
		}
		return list;
	};

	QList<QTextImageFormat> lightImages;
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		lightImages = collectImages();
		return lightImages.size() == 2;
	}(), 15000);
	for(const QTextImageFormat& fmt : lightImages)
	{
		QVERIFY(fmt.name().startsWith(u"inlinemath:///inline-math-"_s));
		QCOMPARE(fmt.verticalAlignment(), QTextCharFormat::AlignMiddle);
		QVERIFY(fmt.width() > 0.0 && fmt.height() > 0.0);
		QVERIFY(!doc->resource(QTextDocument::ImageResource, QUrl(fmt.name())).isNull());
	}
	QVERIFY(doc->toPlainText().contains(u"invalid 1/."_s)); // \frac{1 falls back to Unicode "1/"

	f.workspace->settings()->setTheme(u"dark"_s);
	QList<QTextImageFormat> darkImages;
	QTRY_VERIFY_WITH_TIMEOUT([&] {
		darkImages = collectImages();
		return darkImages.size() == 2
		       && darkImages.at(0).name() != lightImages.at(0).name()
		       && darkImages.at(1).name() != lightImages.at(1).name();
	}(), 15000);
	for(const QTextImageFormat& fmt : darkImages)
	{
		QVERIFY(!doc->resource(QTextDocument::ImageResource, QUrl(fmt.name())).isNull());
	}
	QVERIFY2(warningSpy.isEmpty(), "Inline math rendering or theme switch emitted QML warnings");
}

void TestMainWindow::composerAttachmentOpensLightboxAndRemoveDoesNot()
{
	MainFixture f;
	f.workspace->openSession(u"ses_a"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->sessionId() == u"ses_a"_s);

	QTemporaryDir dir;
	QVERIFY(dir.isValid());
	const QString img1Path = dir.filePath(u"attach_one.png"_s);
	const QString img2Path = dir.filePath(u"attach_two.png"_s);
	QImage img1(12, 12, QImage::Format_RGBA8888);
	img1.fill(Qt::red);
	QVERIFY(img1.save(img1Path, "PNG"));
	QImage img2(16, 16, QImage::Format_RGBA8888);
	img2.fill(Qt::blue);
	QVERIFY(img2.save(img2Path, "PNG"));

	composer::ComposerModel* composer = f.workspace->current()->composer();
	QVERIFY(composer != nullptr);
	composer->attachUrls({QUrl::fromLocalFile(img1Path), QUrl::fromLocalFile(img2Path)});
	QCOMPARE(composer->attachments()->rowCount(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QList<QQuickItem*> previewAreas;
	QList<QQuickItem*> removeAreas;
	QTRY_VERIFY([&] {
		previewAreas.clear();
		removeAreas.clear();
		findItem(window->contentItem(), [&](QQuickItem* item) {
			if(item->objectName() == u"attachmentPreviewArea"_s && item->isVisible())
			{
				previewAreas.append(item);
			}
			else if(item->objectName() == u"attachmentRemoveArea"_s)
			{
				removeAreas.append(item);
			}
			return false;
		});
		return previewAreas.size() == 2 && removeAreas.size() == 2;
	}());
	std::ranges::sort(previewAreas, [](QQuickItem* a, QQuickItem* b) {
		return a->mapToScene(QPointF()).x() < b->mapToScene(QPointF()).x();
	});
	std::ranges::sort(removeAreas, [](QQuickItem* a, QQuickItem* b) {
		return a->mapToScene(QPointF()).x() < b->mapToScene(QPointF()).x();
	});

	const QPoint firstThumbPt = previewAreas.at(0)->mapToScene(QPointF(previewAreas.at(0)->width() / 2.0, previewAreas.at(0)->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, firstThumbPt);
	QQuickItem* lightbox = nullptr;
	QTRY_VERIFY([&] {
		lightbox = findByTypePrefix(window->contentItem(), "Lightbox");
		return lightbox != nullptr && lightbox->property("shown").toBool();
	}());
	QCOMPARE(lightbox->property("currentIndex").toInt(), 0);
	QCOMPARE(lightbox->property("images").toList().size(), 2);
	QTRY_COMPARE(lightbox->property("captionText").toString().contains(u"attach_one.png"_s), true);

	QMetaObject::invokeMethod(lightbox, "close");
	QTRY_VERIFY(!lightbox->property("shown").toBool());
	QTRY_VERIFY(findByTypePrefix(window->contentItem(), "Lightbox") == nullptr);

	const QPoint secondThumbPt = previewAreas.at(1)->mapToScene(QPointF(previewAreas.at(1)->width() / 2.0, previewAreas.at(1)->height() / 2.0)).toPoint();
	QTest::mouseMove(window, secondThumbPt);
	QTRY_VERIFY(removeAreas.at(1)->parentItem()->isVisible());
	const QPoint secondRemovePt = removeAreas.at(1)->mapToScene(QPointF(removeAreas.at(1)->width() / 2.0, removeAreas.at(1)->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, secondRemovePt);
	QTRY_COMPARE(composer->attachments()->rowCount(), 1);
	QCoreApplication::processEvents();
	QVERIFY(findByTypePrefix(window->contentItem(), "Lightbox") == nullptr);
	QVERIFY2(warningSpy.isEmpty(), "Composer attachment lightbox or remove emitted QML warnings");
}

void TestMainWindow::configDialogGeneralDefaultModelVariantSelectsPersistsAndResets()
{
	MainFixture f;
	f.stub.setConfigRawText(u"{\n  \"model\": \"anthropic/claude-sonnet-4#medium\"\n}\n"_s);
	f.stub.setModels(QJsonArray{
		QJsonObject{{u"provider"_s, u"anthropic"_s}, {u"provider_name"_s, u"Anthropic"_s}, {u"id"_s, u"claude-sonnet-4"_s}, {u"name"_s, u"Claude Sonnet 4"_s}, {u"variants"_s, QJsonArray{u"low"_s, u"medium"_s, u"high"_s}}},
		QJsonObject{{u"provider"_s, u"openai"_s}, {u"provider_name"_s, u"OpenAI"_s}, {u"id"_s, u"gpt-5"_s}, {u"name"_s, u"GPT-5"_s}, {u"variants"_s, QJsonArray{u"high"_s}}},
		QJsonObject{{u"provider"_s, u"openai"_s}, {u"provider_name"_s, u"OpenAI"_s}, {u"id"_s, u"gpt-4o"_s}, {u"name"_s, u"GPT-4o"_s}},
	});
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.workspace->config()->models().size(), 3);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"configDialog"_s; });
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	QQuickItem* generalSection = findItem(configDialog, [](QQuickItem* item) { return item->objectName() == u"configGeneralSection"_s; });
	QQuickItem* modelSelect = findItem(configDialog, [](QQuickItem* item) { return item->objectName() == u"generalModelSelect"_s; });
	QQuickItem* variantSelect = findItem(configDialog, [](QQuickItem* item) { return item->objectName() == u"generalModelVariantSelect"_s; });
	QQuickItem* variantReset = findItem(configDialog, [](QQuickItem* item) { return item->objectName() == u"generalModelVariantRow_reset"_s; });
	QVERIFY(generalSection && modelSelect && variantSelect && variantReset);

	QTRY_COMPARE(modelSelect->property("value").toString(), u"anthropic/claude-sonnet-4"_s);
	QCOMPARE(variantSelect->property("value").toString(), u"medium"_s);
	QVERIFY(variantSelect->isEnabled());
	QVERIFY(variantReset->isVisible());

	QMetaObject::invokeMethod(variantSelect, "chooseOption", Q_ARG(QVariant, u"high"_s));
	QCOMPARE(variantSelect->property("value").toString(), u"high"_s);
	QCOMPARE(f.workspace->configEditor()->valueAt({u"model"_s}).toString(), u"anthropic/claude-sonnet-4#high"_s);

	// Switching to a model that supports "high" keeps it; switching to one that does not clears it.
	QMetaObject::invokeMethod(modelSelect, "chooseOption", Q_ARG(QVariant, u"openai/gpt-5"_s));
	QCOMPARE(modelSelect->property("value").toString(), u"openai/gpt-5"_s);
	QCOMPARE(variantSelect->property("value").toString(), u"high"_s);
	QCOMPARE(f.workspace->configEditor()->valueAt({u"model"_s}).toString(), u"openai/gpt-5#high"_s);

	QMetaObject::invokeMethod(modelSelect, "chooseOption", Q_ARG(QVariant, u"openai/gpt-4o"_s));
	QCOMPARE(modelSelect->property("value").toString(), u"openai/gpt-4o"_s);
	QCOMPARE(variantSelect->property("value").toString(), QString());
	QCOMPARE(f.workspace->configEditor()->valueAt({u"model"_s}).toString(), u"openai/gpt-4o"_s);
	QVERIFY(!variantReset->isVisible());

	// Re-selecting a variant and clicking Reset strips only the #variant suffix.
	QMetaObject::invokeMethod(modelSelect, "chooseOption", Q_ARG(QVariant, u"anthropic/claude-sonnet-4"_s));
	QMetaObject::invokeMethod(variantSelect, "chooseOption", Q_ARG(QVariant, u"low"_s));
	QCOMPARE(f.workspace->configEditor()->valueAt({u"model"_s}).toString(), u"anthropic/claude-sonnet-4#low"_s);
	QTRY_VERIFY(variantReset->isVisible());
	QQuickItem* scroller = findByTypePrefix(configDialog, "QQuickFlickable");
	QVERIFY(scroller);
	QQuickItem* contentItem = scroller->property("contentItem").value<QQuickItem*>();
	QVERIFY(contentItem);
	const QPointF resetInContent = variantReset->mapToItem(contentItem, QPointF(0.0, 0.0));
	const qreal viewH = scroller->height();
	const qreal maxY = std::max(0.0, scroller->property("contentHeight").toReal() - viewH);
	scroller->setProperty("contentY", std::clamp(resetInContent.y() - viewH / 2.0 + variantReset->height() / 2.0, 0.0, maxY));
	QCoreApplication::processEvents();
	const QPoint resetPt = variantReset->mapToScene(QPointF(variantReset->width() / 2.0, variantReset->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, resetPt);
	QTRY_COMPARE(f.workspace->configEditor()->valueAt({u"model"_s}).toString(), u"anthropic/claude-sonnet-4"_s);
	QCOMPARE(variantSelect->property("value").toString(), QString());
	QTRY_VERIFY(!variantReset->isVisible());

	// Global proxy defaults to "system", writes "none" or custom URL, validates URL, and resets cleanly.
	QQuickItem* generalProxySelect = findItem(generalSection, [](QQuickItem* item) { return item->objectName() == u"generalProxyModeSelect"_s; });
	QQuickItem* generalProxyUrlField = findItem(generalSection, [](QQuickItem* item) { return item->objectName() == u"generalProxyUrlField"_s; });
	QQuickItem* generalProxyReset = findItem(generalSection, [](QQuickItem* item) { return item->objectName() == u"generalProxyRow_reset"_s; });
	QVERIFY(generalProxySelect && generalProxyUrlField && generalProxyReset);
	QCOMPARE(generalProxySelect->property("value").toString(), u"system"_s);
	QVERIFY(!generalProxyUrlField->isVisible());
	QVERIFY(!generalProxyReset->isVisible());

	QMetaObject::invokeMethod(generalProxySelect, "chooseOption", Q_ARG(QVariant, u"none"_s));
	QCOMPARE(f.workspace->configEditor()->valueAt({u"proxy"_s}).toString(), u"none"_s);
	QVERIFY(!generalProxyUrlField->isVisible());
	QTRY_VERIFY(generalProxyReset->isVisible());

	QMetaObject::invokeMethod(generalProxySelect, "chooseOption", Q_ARG(QVariant, u"custom"_s));
	QTRY_VERIFY(generalProxyUrlField->isVisible());
	generalProxyUrlField->setProperty("text", u"127.0.0.1:7890"_s);
	QMetaObject::invokeMethod(generalProxyUrlField, "edited");
	QVERIFY(generalProxyUrlField->property("hasError").toBool());
	generalProxyUrlField->setProperty("text", u"socks5h://127.0.0.1:1080"_s);
	QMetaObject::invokeMethod(generalProxyUrlField, "edited");
	QVERIFY(!generalProxyUrlField->property("hasError").toBool());
	QCOMPARE(f.workspace->configEditor()->valueAt({u"proxy"_s}).toString(), u"socks5h://127.0.0.1:1080"_s);

	QCoreApplication::processEvents();
	const QPointF proxyResetInContent = generalProxyReset->mapToItem(contentItem, QPointF(0.0, 0.0));
	const qreal proxyMaxY = std::max(0.0, scroller->property("contentHeight").toReal() - viewH);
	scroller->setProperty("contentY", std::clamp(proxyResetInContent.y() - viewH / 2.0 + generalProxyReset->height() / 2.0, 0.0, proxyMaxY));
	QCoreApplication::processEvents();
	const QPoint proxyResetPt = generalProxyReset->mapToScene(QPointF(generalProxyReset->width() / 2.0, generalProxyReset->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, proxyResetPt);
	QTRY_COMPARE(generalProxySelect->property("value").toString(), u"system"_s);
	QTRY_VERIFY(!generalProxyUrlField->isVisible());
	QCOMPARE(generalProxyUrlField->property("text").toString(), QString());
	QVERIFY(!f.workspace->configEditor()->contains({u"proxy"_s}));
	QTRY_VERIFY(!generalProxyReset->isVisible());
	QVERIFY2(warningSpy.isEmpty(), "Default model variant selection or reset emitted QML warnings");
}

void TestMainWindow::configModelDropdownClosesWhenTheTypedModelMatchesNoOption()
{
	MainFixture f;
	f.stub.setConfigRawText(u"{\n  \"model\": \"anthropic/claude-sonnet-4#medium\"\n}\n"_s);
	f.stub.setModels(QJsonArray{
		QJsonObject{{u"provider"_s, u"anthropic"_s}, {u"provider_name"_s, u"Anthropic"_s}, {u"id"_s, u"claude-sonnet-4"_s}, {u"name"_s, u"Claude Sonnet 4"_s}, {u"variants"_s, QJsonArray{u"low"_s, u"medium"_s, u"high"_s}}},
		QJsonObject{{u"provider"_s, u"openai"_s}, {u"provider_name"_s, u"OpenAI"_s}, {u"id"_s, u"gpt-5"_s}, {u"name"_s, u"GPT-5"_s}, {u"variants"_s, QJsonArray{u"high"_s}}},
	});
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.workspace->config()->models().size(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"configDialog"_s; });
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());
	QQuickItem* modelSelect = findItem(configDialog, [](QQuickItem* item) { return item->objectName() == u"generalModelSelect"_s; });
	QVERIFY(modelSelect);
	QTRY_COMPARE(modelSelect->property("value").toString(), u"anthropic/claude-sonnet-4"_s);
	QObject* dropdown = nullptr;
	for(QObject* ch : modelSelect->children())
	{
		if(ch->objectName() == u"selectPopup"_s)
		{
			dropdown = ch;
			break;
		}
	}
	QQuickItem* editor = findByTypePrefix(modelSelect, "QQuickTextInput");
	QVERIFY(dropdown && editor);

	// Typing into the model field opens the dropdown.
	editor->forceActiveFocus();
	QTRY_VERIFY(editor->hasActiveFocus());
	QMetaObject::invokeMethod(editor, "selectAll");
	typeAsciiText(window, u"openai/gpt"_s);
	QTRY_VERIFY(dropdown->property("opened").toBool());
	QCOMPARE(modelSelect->property("value").toString(), u"openai/gpt"_s);

	// The config moves a "#variant" suffix out of the field's value, so the text no longer equals it and no
	// option contains it: the dropdown must close, not stay open as an empty sheet whose modal overlay
	// swallows the first click on Save.
	typeAsciiText(window, u"#high"_s);
	QTRY_VERIFY(!dropdown->property("opened").toBool());
	QCOMPARE(modelSelect->property("value").toString(), u"openai/gpt"_s);
	QCOMPARE(f.workspace->configEditor()->valueAt({u"model"_s}).toString(), u"openai/gpt#high"_s);

	QQuickItem* saveBtn = findItem(configDialog, [](QQuickItem* item) { return item->objectName() == u"configSaveButton"_s; });
	QVERIFY(saveBtn);
	QTRY_VERIFY(saveBtn->isEnabled());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, saveBtn->mapToScene(QPointF(saveBtn->width() / 2.0, saveBtn->height() / 2.0)).toPoint());
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QVERIFY(f.stub.savedConfigRawText().contains(u"\"model\": \"openai/gpt#high\""_s));
	QVERIFY2(warningSpy.isEmpty(), "Typing a model with a variant into the config dialog emitted QML warnings");
}

void TestMainWindow::proseLinkHoverShowsTargetUrlAndMarksBlockedSchemes()
{
	MainFixture f;
	f.stub.setMessages(u"ses_b"_s, QJsonArray{
		QJsonObject{{u"id"_s, u"u1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Links"_s}, {u"time"_s, 1}}}}},
		QJsonObject{{u"id"_s, u"a1"_s}, {u"role"_s, u"assistant"_s}, {u"time"_s, 2}, {u"time_end"_s, 3},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s},
		                                               {u"text"_s, u"Read [the docs](https://example.com/docs) or [this file](file:///etc/hosts) now."_s},
		                                               {u"time"_s, 2}}}}},
	});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->sessionId() == u"ses_b"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* prose = nullptr;
	QTRY_VERIFY([&] {
		QQuickItem* block = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("MarkdownBlock_QMLTYPE")
			       && item->property("content").toString().contains(u"the docs"_s);
		});
		prose = block ? findByTypePrefix(block, "ProseText_QMLTYPE") : nullptr;
		return prose != nullptr;
	}());
	auto* docWrapper = prose->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(docWrapper && docWrapper->textDocument());
	QTextDocument* doc = docWrapper->textDocument();
	QTRY_VERIFY(doc->toPlainText().contains(u"this file"_s));

	const auto middleOf = [&](const QString& label) {
		const int position = int(doc->toPlainText().indexOf(label) + label.size() / 2);
		QRectF rect;
		QMetaObject::invokeMethod(prose, "positionToRectangle", Q_RETURN_ARG(QRectF, rect), Q_ARG(int, position));
		return prose->mapToScene(rect.center()).toPoint();
	};
	const QPoint away(2, 2);

	QTest::mouseMove(window, away);
	// The tip is made when the first link is hovered, not for every text.
	auto* tipLoader = prose->findChild<QQuickItem*>(u"linkPreviewTipLoader"_s);
	QVERIFY(tipLoader);
	QVERIFY(!tipLoader->property("active").toBool());
	QVERIFY(!tipLoader->property("item").value<QObject*>());

	// An allowed link shows its target, beside the pointer and inside the text's width.
	const QPoint docsPoint = middleOf(u"the docs"_s);
	QTest::mouseMove(window, docsPoint);
	QTRY_COMPARE(prose->property("hoveredLink").toString(), u"https://example.com/docs"_s);
	QTRY_VERIFY(tipLoader->property("item").value<QObject*>() != nullptr);
	QObject* tip = tipLoader->property("item").value<QObject*>();
	QCOMPARE(tip->objectName(), u"linkPreviewTip"_s);
	QTRY_VERIFY(tip->property("opened").toBool());
	QCOMPARE(tip->property("text").toString(), u"https://example.com/docs"_s);
	const qreal uiScale = tip->property("uiScale").toReal();
	const qreal tipX = tip->property("x").toReal();
	const qreal tipY = tip->property("y").toReal();
	const qreal tipWidth = tip->property("implicitWidth").toReal() / uiScale;
	const qreal tipHeight = tip->property("implicitHeight").toReal() / uiScale;
	const QPointF pointer = prose->mapFromScene(QPointF(docsPoint));
	QVERIFY(tipX >= 0.0 && tipX + tipWidth <= prose->width() + 0.5);
	QVERIFY(tipX <= pointer.x() + 1.0 && pointer.x() <= tipX + tipWidth + 1.0);
	QVERIFY2(tipY + tipHeight <= pointer.y() || tipY >= pointer.y(), "The tooltip covers the hovered link");

	// A link that cannot be opened says so.
	QTest::mouseMove(window, away);
	QTRY_VERIFY(!tip->property("opened").toBool());
	QTest::mouseMove(window, middleOf(u"this file"_s));
	QTRY_COMPARE(prose->property("hoveredLink").toString(), u"file:///etc/hosts"_s);
	QTRY_VERIFY(tip->property("opened").toBool());
	QCOMPARE(tip->property("text").toString(), u"Blocked link: file:///etc/hosts"_s);

	QTest::mouseMove(window, away);
	QTRY_VERIFY(!tip->property("opened").toBool());
	QVERIFY2(warningSpy.isEmpty(), "Hovering links emitted QML warnings");
}

void TestMainWindow::metaBlockAgentColorMatchesAgentPickerAndComposerTags()
{
	MainFixture f;
	f.stub.setAgents(QJsonArray{
		QJsonObject{{u"name"_s, u"build"_s}, {u"description"_s, u"Build"_s}},
		QJsonObject{{u"name"_s, u"plan"_s}, {u"description"_s, u"Plan"_s}},
		QJsonObject{{u"name"_s, u"explore"_s}, {u"description"_s, u"Explore"_s}},
		QJsonObject{{u"name"_s, u"review"_s}, {u"description"_s, u"Review"_s}},
		QJsonObject{{u"name"_s, u"styled"_s}, {u"description"_s, u"Styled"_s}, {u"color"_s, u"#336699"_s}},
	});
	f.workspace->reloadConfig();
	QTRY_COMPARE(f.workspace->config()->agents().size(), 5);
	f.stub.setSession(u"ses_b"_s, sessionInfoJson(u"ses_b"_s, {.title = u"Session ses_b"_s, .agent = u"review"_s, .createdAt = 2}));

	const auto reply = [](const QString& id, qint64 time, const QString& agent) {
		return QJsonObject{{u"id"_s, id}, {u"role"_s, u"assistant"_s}, {u"time"_s, time}, {u"time_end"_s, time + 1}, {u"agent"_s, agent},
		                   {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Reply from "_s + agent}, {u"time"_s, time}}}}};
	};
	f.stub.setMessages(u"ses_b"_s, QJsonArray{
		QJsonObject{{u"id"_s, u"u1"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Colors"_s}, {u"time"_s, 1}}}}},
		reply(u"a1"_s, 2, u"review"_s),
		reply(u"a2"_s, 4, u"styled"_s),
		reply(u"a3"_s, 6, u"ghost"_s),
	});
	f.workspace->openSession(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->sessionId() == u"ses_b"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QObject* theme = engine.singletonInstance<QObject*>("RefGui", "Theme");
	QVERIFY(theme);
	const auto paletteColor = [theme](const QString& spec, int index) {
		QVariant result;
		QMetaObject::invokeMethod(theme, "agentColor", Q_RETURN_ARG(QVariant, result), Q_ARG(QVariant, spec), Q_ARG(QVariant, index));
		return qvariant_cast<QColor>(result);
	};
	const auto hashedColor = [theme](const QString& key) {
		QVariant result;
		QMetaObject::invokeMethod(theme, "hashColor", Q_RETURN_ARG(QVariant, result), Q_ARG(QVariant, key));
		return qvariant_cast<QColor>(result);
	};
	// `review` is the fourth agent and has no color: the palette entry of its place. `styled` names its own.
	const QColor reviewColor = paletteColor(QString(), 3);
	const QColor styledColor = paletteColor(u"#336699"_s, 4);
	QVERIFY(reviewColor.isValid() && styledColor.isValid());

	const auto metaColor = [&](const QString& agent) {
		QQuickItem* meta = findItem(window->contentItem(), [&](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("MetaBlock_QMLTYPE")
			       && item->property("agent").toString() == agent;
		});
		return meta ? qvariant_cast<QColor>(meta->property("agentColor")) : QColor();
	};
	const auto composerColor = [&] {
		QQuickItem* chip = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ComposerChip")
			       && item->property("iconName").toString() == u"agent"_s;
		});
		return chip ? qvariant_cast<QColor>(chip->property("iconColor")) : QColor();
	};

	QTRY_COMPARE(metaColor(u"review"_s), reviewColor);
	QTRY_COMPARE(composerColor(), reviewColor);
	QTRY_COMPARE(metaColor(u"styled"_s), styledColor);
	QTRY_COMPARE(metaColor(u"ghost"_s), hashedColor(u"ghost"_s));

	f.workspace->setAgent(u"ses_b"_s, u"styled"_s);
	QTRY_COMPARE(composerColor(), styledColor);

	f.workspace->commands()->run(u"agents"_s);
	QQuickItem* agentsDialog = nullptr;
	QTRY_VERIFY([&] {
		agentsDialog = findByTypePrefix(window->contentItem(), "AgentsDialog_QMLTYPE");
		return agentsDialog != nullptr;
	}());
	const auto dotColors = [&] {
		QList<QColor> colors;
		findItem(agentsDialog, [&](QQuickItem* item) {
			const bool isDot = QByteArray(item->metaObject()->className()).startsWith("QQuickRectangle")
			                   && qFuzzyCompare(item->width(), 8.0) && qFuzzyCompare(item->height(), 8.0);
			if(isDot)
			{
				colors.append(qvariant_cast<QColor>(item->property("color")));
			}
			return false;
		});
		return colors;
	};
	QTRY_VERIFY(dotColors().contains(reviewColor) && dotColors().contains(styledColor));

	QVERIFY2(warningSpy.isEmpty(), "Agent colors emitted QML warnings");
}

void TestMainWindow::undoRemovesTailRowsInOneBatchAndSettlesAtTheNewEnd()
{
	MainFixture f;
	f.workspace->openSession(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->sessionId() == u"ses_b"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	QQuickItem* chat = nullptr;
	QTRY_VERIFY([&] {
		chat = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ChatView")
			       && item->property("sessionId").toString() == u"ses_b"_s;
		});
		return chat != nullptr && chat->property("count").toInt() > 0;
	}());
	auto* contentItem = chat->property("contentItem").value<QQuickItem*>();
	QVERIFY(contentItem);

	const auto atEnd = [chat] {
		return chat->property("following").toBool()
		       && std::abs(chat->property("contentY").toReal() - chat->property("followTarget").toReal()) <= 1.5;
	};
	// No row that was removed stays behind holding its place (ListView.delayRemove).
	const auto noRemovedRowLeft = [contentItem] {
		for(QQuickItem* child : contentItem->childItems())
		{
			const bool isRow = QByteArray(child->metaObject()->className()).contains("Block_QMLTYPE");
			if(isRow && child->property("index").toInt() < 0)
			{
				return false;
			}
		}
		return true;
	};
	QTRY_VERIFY_WITH_TIMEOUT(atEnd(), 10000);

	// Undoes the prompts from pair `firstPair` to `lastPair`: the backend removes their messages newest first.
	const auto undoFrom = [&](int firstPair, int lastPair, bool expectLargeJump) {
		QSignalSpy batchSpy(chat, SIGNAL(batchRemovingChanged()));
		QSignalSpy settleSpy(chat, SIGNAL(undoSettlingChanged()));
		const int rowsBefore = chat->property("count").toInt();
		for(int pair = lastPair; pair >= firstPair; --pair)
		{
			for(const QString& id : {u"a%1"_s.arg(pair), u"u%1"_s.arg(pair)})
			{
				f.fake.send({{u"kind"_s, u"event"_s},
				             {u"session_id"_s, u"ses_b"_s},
				             {u"event"_s, QJsonObject{{u"type"_s, u"removed"_s}, {u"message_id"_s, id}}}});
			}
		}
		QTRY_VERIFY(chat->property("count").toInt() < rowsBefore);
		QTRY_VERIFY(batchSpy.count() >= 2 && !chat->property("batchRemoving").toBool());
		if(expectLargeJump)
		{
			// The settle starts in a Qt.callLater after the batch ends; wait for it before waiting for it to end.
			QTRY_VERIFY(settleSpy.count() >= 2);
		}
		QTRY_VERIFY(!chat->property("undoSettling").toBool());
		QTRY_COMPARE(contentItem->opacity(), 1.0);
		QTRY_VERIFY_WITH_TIMEOUT(atEnd(), 10000);
		QTRY_VERIFY(noRemovedRowLeft());
	};

	// One prompt at the end: the view glides a short way to the new end.
	undoFrom(23, 23, false);
	QVERIFY(!QTest::currentTestFailed());
	// Many prompts: the new end is over a screen away, so the rows dissolve and the view cuts there.
	undoFrom(9, 22, true);
	QVERIFY(!QTest::currentTestFailed());

	QVERIFY2(warningSpy.isEmpty(), "Undo removal emitted QML warnings");
}

void TestMainWindow::sessionMessagesFoldRenderRichContentAndJumpToSource()
{
	MainFixture f;
	refgui::mermaid::MermaidService mermaidService;
	refgui::math::MathService mathService;

	const QString spawnText = u"[Session created by \"alpha\" (id ses_a)]\n\nSpawn **task** body\n\n[When you finish or get blocked, report to \"alpha\".]"_s;
	const QString richPayload = u"Hello **peer** and $a^2$ and ![pic](https://example.com/a.png)\n\n"
	                            u"```cpp\nint x = 1;\n```\n\n"
	                            u"```mermaid\nflowchart LR\nA-->B\n```\n\n"
	                            u"$$E = mc^2$$\n\n"
	                            u"| K | V |\n| :--- | ---: |\n| A | 1 |"_s;
	const QString peerText = u"[Message from session \"alpha\" (id ses_a)]\n\n"_s
	                         + richPayload
	                         + u"\n\n[Reply with send_message to \"ses_a\" if a reply is needed.]"_s;
	const QString missingPeerText = u"[Message from session \"ghost\" (id ses_missing)]\n\nMissing source body\n\n[Reply with send_message to \"ses_missing\" if a reply is needed.]"_s;

	f.stub.setSession(u"ses_a"_s, sessionInfoJson(u"ses_a"_s, {.name = u"alpha"_s, .title = u"Session ses_a"_s, .createdAt = 1}));
	f.stub.setSession(u"ses_b"_s, sessionInfoJson(u"ses_b"_s, {.name = u"beta"_s, .title = u"Session ses_b"_s, .createdAt = 2}));
	f.stub.broadcastSessions();
	QTRY_VERIFY(f.workspace->knownSessions().value(u"ids"_s).toMap().contains(u"ses_a"_s));
	QTRY_COMPARE(f.workspace->knownSessions().value(u"names"_s).toMap().value(u"alpha"_s).toString(), u"ses_a"_s);
	f.stub.addArchivedHistory(u"ses_old_hist"_s, sessionInfoJson(u"ses_old_hist"_s, {.name = u"old_worker"_s, .title = u"Old archived session"_s, .createdAt = 0, .live = false}));
	QJsonArray oldHistMessages{
		QJsonObject{{u"id"_s, u"m_old_target"_s},
		            {u"role"_s, u"user"_s},
		            {u"time"_s, 1},
		            {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Archived target prompt"_s}, {u"time"_s, 1}}}}},
	};
	for(int i = 1; i < 16; ++i)
	{
		oldHistMessages.append(QJsonObject{{u"id"_s, u"m_old_%1"_s.arg(i)},
		                                   {u"role"_s, i % 2 == 0 ? u"user"_s : u"assistant"_s},
		                                   {u"time"_s, 1 + i},
		                                   {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
		                                   {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Archived filler %1\nSecond line"_s.arg(i)}, {u"time"_s, 1 + i}}}}});
	}
	f.stub.setMessages(u"ses_old_hist"_s, oldHistMessages);

	const auto makeToolPart = [](const QString& callId, const QString& name, const QJsonObject& input, const QString& output, const QJsonObject& meta) {
		return QJsonObject{{u"type"_s, u"tool"_s},
		                   {u"call_id"_s, callId},
		                   {u"name"_s, name},
		                   {u"purpose"_s, u"Cross session"_s},
		                   {u"input"_s, input},
		                   {u"state"_s, u"done"_s},
		                   {u"output"_s, output},
		                   {u"meta"_s, meta},
		                   {u"time"_s, 1}};
	};

	// ses_a has 60 messages, tail window [10, 60); older seq 2 holds the send_message that sent msg_old_peer.
	QJsonArray sesAAll;
	QJsonArray sesALayoutMetas;
	constexpr int SesATotal = 60;
	constexpr int SesAStartSeq = 10;
	for(int i = 0; i < SesATotal; ++i)
	{
		QJsonObject msg;
		QString toolName;
		if(i == 2)
		{
			toolName = u"send_message"_s;
			msg = QJsonObject{{u"id"_s, u"a_old_send"_s},
			                  {u"role"_s, u"assistant"_s},
			                  {u"time"_s, 10 + i},
			                  {u"time_end"_s, 11 + i},
			                  {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
			                  {u"parts"_s, QJsonArray{makeToolPart(u"c_old_send"_s, toolName,
			                                                       QJsonObject{{u"to"_s, u"beta"_s}, {u"message"_s, richPayload}},
			                                                       u"Delivered to \"beta\" (ses_b). Message id msg_old_peer."_s,
			                                                       QJsonObject{{u"session_id"_s, u"ses_b"_s}, {u"message_id"_s, u"msg_old_peer"_s}})}}};
		}
		else if(i == 14)
		{
			msg = QJsonObject{{u"id"_s, u"m_in_a"_s},
			                  {u"role"_s, u"user"_s},
			                  {u"time"_s, 10 + i},
			                  {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
			                  {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Target inside window"_s}, {u"time"_s, 10 + i}}}}};
		}
		else
		{
			const bool isUser = i % 2 == 0;
			msg = QJsonObject{{u"id"_s, u"a_msg_%1"_s.arg(i)},
			                  {u"role"_s, isUser ? u"user"_s : u"assistant"_s},
			                  {u"time"_s, 10 + i},
			                  {u"time_end"_s, isUser ? QJsonValue() : QJsonValue(11 + i)},
			                  {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
			                  {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"SesA line %1\nSecond line"_s.arg(i)}, {u"time"_s, 10 + i}}}}};
		}
		sesAAll.append(msg);
		if(i < SesAStartSeq)
		{
			QJsonObject partMeta{{u"kind"_s, toolName.isEmpty() ? u"text"_s : u"tool"_s}};
			if(!toolName.isEmpty())
			{
				partMeta.insert(u"tool"_s, toolName);
			}
			sesALayoutMetas.append(QJsonObject{{u"seq"_s, i},
			                                   {u"id"_s, msg.value(u"id"_s)},
			                                   {u"role"_s, msg.value(u"role"_s)},
			                                   {u"parts"_s, QJsonArray{partMeta}}});
		}
	}
	f.stub.setPagedMessages(u"ses_a"_s, sesAAll, SesAStartSeq, sesALayoutMetas);

	QJsonArray sesBMessages{
		QJsonObject{{u"id"_s, u"u_spawn"_s},
		            {u"role"_s, u"user"_s},
		            {u"time"_s, 1},
		            {u"source"_s, QJsonObject{{u"kind"_s, u"spawn"_s}, {u"from_id"_s, u"ses_a"_s}, {u"from_name"_s, u"alpha"_s}}},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, spawnText}, {u"time"_s, 1}}}}},
		QJsonObject{{u"id"_s, u"u_peer"_s},
		            {u"role"_s, u"user"_s},
		            {u"time"_s, 2},
		            {u"source"_s, QJsonObject{{u"kind"_s, u"peer"_s}, {u"from_id"_s, u"ses_a"_s}, {u"from_name"_s, u"alpha"_s}, {u"msg_id"_s, u"msg_old_peer"_s}}},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, peerText}, {u"time"_s, 2}}}}},
		QJsonObject{{u"id"_s, u"u_peer_missing"_s},
		            {u"role"_s, u"user"_s},
		            {u"time"_s, 3},
		            {u"source"_s, QJsonObject{{u"kind"_s, u"peer"_s}, {u"from_id"_s, u"ses_missing"_s}, {u"from_name"_s, u"ghost"_s}, {u"msg_id"_s, u"msg_gone"_s}}},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, missingPeerText}, {u"time"_s, 3}}}}},
		QJsonObject{{u"id"_s, u"u_peer_old"_s},
		            {u"role"_s, u"user"_s},
		            {u"time"_s, 4},
		            {u"source"_s, QJsonObject{{u"kind"_s, u"peer"_s}, {u"from_id"_s, u"ses_old_hist"_s}, {u"from_name"_s, u"old_worker"_s}, {u"msg_id"_s, u"m_old_src"_s}}},
		            {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"[Message from session \"old_worker\" (id ses_old_hist)]\n\nFrom archived session\n\n[Reply with send_message to \"ses_old_hist\" if a reply is needed.]"_s}, {u"time"_s, 4}}}}},
	};
	for(int i = 0; i < 8; ++i)
	{
		sesBMessages.append(QJsonObject{{u"id"_s, u"u_fill_%1"_s.arg(i)},
		                                {u"role"_s, u"user"_s},
		                                {u"time"_s, 4 + i},
		                                {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
		                                {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Filler %1"_s.arg(i)}, {u"time"_s, 4 + i}}}}});
	}
	sesBMessages.append(QJsonObject{
		{u"id"_s, u"a_tools"_s},
		{u"role"_s, u"assistant"_s},
		{u"time"_s, 20},
		{u"time_end"_s, 21},
		{u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
		{u"parts"_s, QJsonArray{
			makeToolPart(u"c_send_ok"_s, u"send_message"_s,
			             QJsonObject{{u"to"_s, u"alpha"_s}, {u"message"_s, richPayload}},
			             u"Delivered to \"alpha\" (ses_a). Message id m_in_a."_s,
			             QJsonObject{{u"session_id"_s, u"ses_a"_s}, {u"message_id"_s, u"m_in_a"_s}}),
			makeToolPart(u"c_create_ok"_s, u"create_session"_s,
			             QJsonObject{{u"name"_s, u"alpha"_s}, {u"agent"_s, u"build"_s}, {u"prompt"_s, u"Initial **spawn** prompt"_s}},
			             u"Created session \"alpha\" (id ses_a) with agent build in /work."_s,
			             QJsonObject{{u"session_id"_s, u"ses_a"_s}}),
			makeToolPart(u"c_send_missing"_s, u"send_message"_s,
			             QJsonObject{{u"to"_s, u"ses_missing"_s}, {u"message"_s, u"Nobody here"_s}},
			             u"Delivered to \"ses_missing\" (ses_missing). Message id msg_x."_s,
			             QJsonObject{{u"session_id"_s, u"ses_missing"_s}, {u"message_id"_s, u"msg_x"_s}}),
			makeToolPart(u"c_send_old"_s, u"send_message"_s,
			             QJsonObject{{u"to"_s, u"ses_old_hist"_s}, {u"message"_s, u"Ping old archived session"_s}},
			             u"Delivered to \"old_worker\" (ses_old_hist). Message id m_old_target."_s,
			             QJsonObject{{u"session_id"_s, u"ses_old_hist"_s}, {u"message_id"_s, u"m_old_target"_s}}),
		}}});
	f.stub.setMessages(u"ses_b"_s, sesBMessages);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->sessionId() == u"ses_b"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);
	engine.addImageProvider(u"math"_s, new refgui::math::MathImageProvider(&mathService));
	engine.rootContext()->setContextProperty(u"MathRenderer"_s, &mathService);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	auto findUserBlockBySender = [&](const QString& source, const QString& senderId) {
		return findItem(window->contentItem(), [&](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("UserBlock_QMLTYPE")
			       && item->property("source").toString() == source
			       && item->property("senderId").toString() == senderId;
		});
	};
	auto findToolBlockByCallId = [&](const QString& callId) {
		return findItem(window->contentItem(), [&](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ToolBlock_QMLTYPE")
			       && item->property("callId").toString() == callId;
		});
	};
	auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};

	QQuickItem* chatView = nullptr;
	QTRY_VERIFY([&] {
		chatView = findByTypePrefix(window->contentItem(), "ChatView");
		return chatView != nullptr && chatView->property("sessionId").toString() == u"ses_b"_s;
	}());
	auto* chatContentItem = chatView->property("contentItem").value<QQuickItem*>();
	QVERIFY(chatContentItem);
	const auto clickInChat = [&](QQuickItem* target, const QPointF& localPt) {
		const auto inChatViewport = [&] {
			const qreal chatTop = chatView->mapToScene(QPointF(0.0, 0.0)).y();
			const qreal chatBottom = chatTop + chatView->height();
			const qreal ptY = target->mapToScene(localPt).y();
			const qreal minVisibleY = chatView->property("atYBeginning").toBool() ? 4.0 : 48.0;
			return ptY >= chatTop + minVisibleY && ptY <= chatBottom - 4.0;
		};
		if(!inChatViewport() || (chatView->property("following").toBool() && !chatView->property("atYEnd").toBool()))
		{
			chatView->setProperty("following", false);
			QMetaObject::invokeMethod(chatView, "stopScrollMotion");
			const qreal targetY = target->mapToItem(chatContentItem, QPointF(0.0, 0.0)).y();
			const qreal minY = chatView->property("minContentY").toReal();
			const qreal maxY = chatView->property("maxContentY").toReal();
			const qreal desiredY = std::clamp(targetY - 64.0, minY, maxY);
			QMetaObject::invokeMethod(chatView, "scrollTo", Q_ARG(QVariant, desiredY), Q_ARG(QVariant, false));
		}
		QTRY_VERIFY(inChatViewport());
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, target->mapToScene(localPt).toPoint());
	};
	const auto countAttachTo = [&](const QString& sid) {
		int count = 0;
		for(const QJsonObject& req : f.fake.requests())
		{
			if(req.value(u"op"_s).toString() == u"attach"_s && req.value(u"session_id"_s).toString() == sid)
			{
				++count;
			}
		}
		return count;
	};
	const auto verifyRichContentTree = [&](QQuickItem* root, bool expectMarkdownProse) {
		QQuickItem* rich = nullptr;
		QTRY_VERIFY([&] {
			rich = findItem(root, [](QQuickItem* item) {
				return QByteArray(item->metaObject()->className()).startsWith("RichContent_QMLTYPE")
				       && item->isVisible() && item->height() > 0.0;
			});
			return rich != nullptr;
		}());
		QList<QQuickItem*> proseItems;
		findItem(rich, [&](QQuickItem* item) {
			if(QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE"))
			{
				proseItems.append(item);
			}
			return false;
		});
		QVERIFY(!proseItems.isEmpty());
		if(expectMarkdownProse)
		{
			auto* firstDocWrap = proseItems.first()->property("textDocument").value<QQuickTextDocument*>();
			QVERIFY(firstDocWrap && firstDocWrap->textDocument());
			const QTextDocument* firstDoc = firstDocWrap->textDocument();
			const QString firstProse = firstDoc->toPlainText();
			QVERIFY(firstProse.contains(u"Hello"_s));
			QVERIFY(firstProse.contains(u"pic"_s));
			QString picHref;
			for(QTextBlock block = firstDoc->begin(); block.isValid(); block = block.next())
			{
				for(auto it = block.begin(); !it.atEnd(); ++it)
				{
					const QTextFragment frag = it.fragment();
					if(frag.text().contains(u"pic"_s) && frag.charFormat().isAnchor())
					{
						picHref = frag.charFormat().anchorHref();
						break;
					}
				}
			}
			QCOMPARE(picHref, u"https://example.com/a.png"_s);
			QVERIFY(!firstProse.contains(u"[Message from session"_s));
			QVERIFY(!firstProse.contains(u"[Reply with send_message"_s));
		}
		QList<QQuickItem*> codeCards;
		findItem(rich, [&](QQuickItem* item) {
			if(QByteArray(item->metaObject()->className()).startsWith("CodeCard_QMLTYPE"))
			{
				codeCards.append(item);
			}
			return false;
		});
		QCOMPARE(codeCards.size(), 2);
		QCOMPARE(codeCards.at(0)->property("language").toString(), u"cpp"_s);
		QCOMPARE(codeCards.at(0)->property("content").toString(), u"int x = 1;"_s);
		QCOMPARE(codeCards.at(1)->property("language").toString(), u"mermaid"_s);
		if(mermaidService.isAvailable())
		{
			QQuickItem* diagramImg = findItem(codeCards.at(1), [](QQuickItem* item) {
				return QByteArray(item->metaObject()->className()).startsWith("QQuickImage");
			});
			QVERIFY(diagramImg);
			QTRY_VERIFY_WITH_TIMEOUT(diagramImg->property("status").toInt() == 1, 15000);
		}
		QQuickItem* mathCard = findByTypePrefix(rich, "MathCard_QMLTYPE");
		QVERIFY(mathCard);
		QCOMPARE(mathCard->property("content").toString(), u"E = mc^2"_s);
		if(mathService.isAvailable())
		{
			QQuickItem* formulaImg = findItem(mathCard, [](QQuickItem* item) {
				return QByteArray(item->metaObject()->className()).startsWith("QQuickImage");
			});
			QVERIFY(formulaImg);
			QTRY_VERIFY_WITH_TIMEOUT(formulaImg->property("status").toInt() == 1, 15000);
		}
		QQuickItem* tableCard = findByTypePrefix(rich, "TableCard_QMLTYPE");
		QVERIFY(tableCard && tableCard->height() > 0.0);
	};

	// 1. UserBlock: peer/spawn fold, rich content without envelope, and missing-session gating.
	QQuickItem* spawnBlock = nullptr;
	QQuickItem* peerBlock = nullptr;
	QQuickItem* missingPeerBlock = nullptr;
	QTRY_VERIFY([&] {
		spawnBlock = findUserBlockBySender(u"spawn"_s, u"ses_a"_s);
		peerBlock = findUserBlockBySender(u"peer"_s, u"ses_a"_s);
		missingPeerBlock = findUserBlockBySender(u"peer"_s, u"ses_missing"_s);
		return spawnBlock != nullptr && peerBlock != nullptr && missingPeerBlock != nullptr;
	}());
	QVERIFY(!spawnBlock->property("expanded").toBool());
	QVERIFY(!peerBlock->property("expanded").toBool());
	QVERIFY(peerBlock->property("hasSessionLink").toBool());
	QVERIFY(!missingPeerBlock->property("hasSessionLink").toBool());
	QVERIFY(!spawnBlock->property("followedByReasoning").toBool());
	QVERIFY(!peerBlock->property("followedByReasoning").toBool());
	QCOMPARE(spawnBlock->property("defaultBottomGap").toReal(), 14.0);
	QCOMPARE(peerBlock->property("defaultBottomGap").toReal(), 14.0);
	QVERIFY(findByTypePrefix(spawnBlock, "RichContent_QMLTYPE") == nullptr);
	QVERIFY(findByTypePrefix(peerBlock, "RichContent_QMLTYPE") == nullptr);

	QQuickItem* peerToggle = findByName(peerBlock, u"sessionMessageToggle"_s);
	QQuickItem* peerPrefix = findByName(peerBlock, u"sessionMessagePrefix"_s);
	QQuickItem* peerSuffix = findByName(peerBlock, u"sessionMessageSuffix"_s);
	QQuickItem* peerSenderLink = findByName(peerBlock, u"sessionMessageSenderLink"_s);
	QQuickItem* missingPeerSenderLink = findByName(missingPeerBlock, u"sessionMessageSenderLink"_s);
	QQuickItem* spawnToggle = findByName(spawnBlock, u"sessionMessageToggle"_s);
	QVERIFY(peerToggle && peerPrefix && peerSuffix && peerSenderLink && missingPeerSenderLink && spawnToggle);
	QVERIFY(peerToggle->isVisible() && peerPrefix->isVisible() && peerSuffix->isVisible() && peerSenderLink->isVisible() && missingPeerSenderLink->isVisible() && spawnToggle->isVisible());
	QQuickItem* peerSenderText = findByTypePrefix(peerSenderLink, "QQuickText");
	QVERIFY(peerSenderText);
	QCOMPARE(peerSenderText->property("text").toString(), u"Session ses_a"_s);

	// Clicking a non-existent source session link does nothing.
	const int attachMissingBefore = countAttachTo(u"ses_missing"_s);
	clickInChat(missingPeerSenderLink, QPointF(missingPeerSenderLink->width() / 2.0, missingPeerSenderLink->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTest::qWait(80);
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	QCOMPARE(countAttachTo(u"ses_missing"_s), attachMissingBefore);

	// Clicking prefix/suffix expands/collapses the message without jumping to source session.
	clickInChat(peerPrefix, QPointF(peerPrefix->width() / 2.0, peerPrefix->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(peerBlock->property("expanded").toBool());
	QTRY_VERIFY(!peerBlock->property("folding").toBool());
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	verifyRichContentTree(peerBlock, true);
	if(QTest::currentTestFailed())
	{
		return;
	}
	clickInChat(peerSuffix, QPointF(peerSuffix->width() / 2.0, peerSuffix->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!peerBlock->property("expanded").toBool());
	QTRY_VERIFY(!peerBlock->property("folding").toBool());
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	QTRY_VERIFY(findByTypePrefix(peerBlock, "RichContent_QMLTYPE") == nullptr);

	// Clicking right-side toggle also expands/collapses cleanly.
	clickInChat(peerToggle, QPointF(peerToggle->width() - 8.0, peerToggle->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(peerBlock->property("expanded").toBool());
	QTRY_VERIFY(!peerBlock->property("folding").toBool());
	clickInChat(peerToggle, QPointF(peerToggle->width() - 8.0, peerToggle->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!peerBlock->property("expanded").toBool());
	QTRY_VERIFY(!peerBlock->property("folding").toBool());
	QTRY_VERIFY(findByTypePrefix(peerBlock, "RichContent_QMLTYPE") == nullptr);
	// Expand spawn message and verify envelope stripped.
	clickInChat(spawnToggle, QPointF(spawnToggle->width() - 8.0, spawnToggle->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(spawnBlock->property("expanded").toBool());
	QTRY_VERIFY(!spawnBlock->property("folding").toBool());
	QQuickItem* spawnRich = nullptr;
	QTRY_VERIFY([&] {
		spawnRich = findByTypePrefix(spawnBlock, "RichContent_QMLTYPE");
		return spawnRich != nullptr && spawnRich->isVisible() && spawnRich->height() > 0.0;
	}());
	QQuickItem* spawnProse = findByTypePrefix(spawnRich, "ProseText_QMLTYPE");
	QVERIFY(spawnProse);
	auto* spawnDocWrap = spawnProse->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(spawnDocWrap && spawnDocWrap->textDocument());
	const QString spawnPlainText = spawnDocWrap->textDocument()->toPlainText();
	QVERIFY(spawnPlainText.contains(u"Spawn"_s));
	QVERIFY(!spawnPlainText.contains(u"[Session created by"_s));
	QVERIFY(!spawnPlainText.contains(u"[When you finish or get blocked"_s));

	// 2. SessionBody: RichContent rendering, non-existent target non-clickable, and forward jump to target message.
	QQuickItem* sendOkBlock = nullptr;
	QQuickItem* createOkBlock = nullptr;
	QQuickItem* sendMissingBlock = nullptr;
	QTRY_VERIFY([&] {
		sendOkBlock = findToolBlockByCallId(u"c_send_ok"_s);
		createOkBlock = findToolBlockByCallId(u"c_create_ok"_s);
		sendMissingBlock = findToolBlockByCallId(u"c_send_missing"_s);
		return sendOkBlock != nullptr && createOkBlock != nullptr && sendMissingBlock != nullptr;
	}());
	QVERIFY(QMetaObject::invokeMethod(sendOkBlock, "toggleExpanded"));
	QVERIFY(QMetaObject::invokeMethod(createOkBlock, "toggleExpanded"));
	QVERIFY(QMetaObject::invokeMethod(sendMissingBlock, "toggleExpanded"));
	QTRY_VERIFY(sendOkBlock->property("open").toBool() && !sendOkBlock->property("folding").toBool());
	QTRY_VERIFY(createOkBlock->property("open").toBool() && !createOkBlock->property("folding").toBool());
	QTRY_VERIFY(sendMissingBlock->property("open").toBool() && !sendMissingBlock->property("folding").toBool());

	verifyRichContentTree(sendOkBlock, true);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QQuickItem* createRich = nullptr;
	QTRY_VERIFY([&] {
		createRich = findItem(createOkBlock, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("RichContent_QMLTYPE")
			       && item->isVisible() && item->height() > 0.0;
		});
		return createRich != nullptr;
	}());
	QQuickItem* createProse = nullptr;
	QTRY_VERIFY([&] {
		createProse = findByTypePrefix(createRich, "ProseText_QMLTYPE");
		return createProse != nullptr;
	}());
	auto* createDoc = createProse->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(createDoc && createDoc->textDocument());
	QCOMPARE(createProse->property("markdownSource").toString(), u"Initial **spawn** prompt"_s);
	QVERIFY(createDoc->textDocument()->toPlainText().contains(u"Initial spawn prompt"_s));

	QQuickItem* sendMissingBody = findByTypePrefix(sendMissingBlock, "SessionBody_QMLTYPE");
	QQuickItem* sendMissingLink = findByName(sendMissingBlock, u"sessionToolTargetLink"_s);
	QVERIFY(sendMissingBody && sendMissingLink);
	QVERIFY(!sendMissingBody->property("hasTargetLink").toBool());
	clickInChat(sendMissingLink, QPointF(sendMissingLink->width() / 2.0, sendMissingLink->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTest::qWait(80);
	QCOMPARE(f.workspace->currentId(), u"ses_b"_s);
	QCOMPARE(countAttachTo(u"ses_missing"_s), attachMissingBefore);

	// Click send_message target link: jumps to ses_a at m_in_a (seq 14, in window [10, 60)).
	QQuickItem* sendOkBody = findByTypePrefix(sendOkBlock, "SessionBody_QMLTYPE");
	QQuickItem* sendOkLink = findByName(sendOkBlock, u"sessionToolTargetLink"_s);
	QVERIFY(sendOkBody && sendOkLink);
	QVERIFY(sendOkBody->property("hasTargetLink").toBool());
	clickInChat(sendOkLink, QPointF(sendOkLink->width() / 2.0, sendOkLink->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTRY_COMPARE(chatView->property("sessionId").toString(), u"ses_a"_s);
	QTRY_VERIFY(!chatView->property("following").toBool());
	const int inWinRow = f.workspace->current()->firstRowForSeq(14);
	QVERIFY(inWinRow >= 0);
	QTRY_VERIFY([&] {
		QQuickItem* rowItem = nullptr;
		QMetaObject::invokeMethod(chatView, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, rowItem), Q_ARG(int, inWinRow));
		if(rowItem == nullptr)
		{
			return false;
		}
		const qreal cy = chatView->property("contentY").toReal();
		return rowItem->y() + rowItem->height() >= cy && rowItem->y() <= cy + chatView->height();
	}());

	// Switch back to ses_b and click create_session target link (no message_id -> seq 0).
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QTRY_COMPARE(chatView->property("sessionId").toString(), u"ses_b"_s);
	QTRY_VERIFY([&] {
		createOkBlock = findToolBlockByCallId(u"c_create_ok"_s);
		return createOkBlock != nullptr;
	}());
	QTRY_VERIFY(createOkBlock->property("open").toBool() && !createOkBlock->property("folding").toBool());
	QQuickItem* createOkLink = nullptr;
	QTRY_VERIFY([&] {
		createOkLink = findByName(createOkBlock, u"sessionToolTargetLink"_s);
		return createOkLink != nullptr && createOkLink->isVisible();
	}());
	clickInChat(createOkLink, QPointF(createOkLink->width() / 2.0, createOkLink->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTRY_COMPARE(chatView->property("sessionId").toString(), u"ses_a"_s);
	QTRY_COMPARE(f.workspace->current()->loadedStart(), 0);
	QTRY_VERIFY(!chatView->property("following").toBool());
	const int firstSeqRow = f.workspace->current()->firstRowForSeq(0);
	QVERIFY(firstSeqRow >= 0);
	QTRY_VERIFY([&] {
		QQuickItem* rowItem = nullptr;
		QMetaObject::invokeMethod(chatView, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, rowItem), Q_ARG(int, firstSeqRow));
		if(rowItem == nullptr)
		{
			return false;
		}
		const qreal cy = chatView->property("contentY").toReal();
		return rowItem->y() + rowItem->height() >= cy && rowItem->y() <= cy + chatView->height();
	}());

	// 3. Click peerBlock source link in ses_b: jumps back to ses_a and locates send_message at seq 2 via olderMeta.
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QTRY_COMPARE(chatView->property("sessionId").toString(), u"ses_b"_s);
	auto* sesBModel = f.workspace->session(u"ses_b"_s)->blocks();
	QVERIFY(sesBModel);
	int peerModelRow = -1;
	for(int r = 0; r < sesBModel->rowCount(); ++r)
	{
		if(sesBModel->index(r, 0).data(refgui::session::ConversationModel::KindRole).toString() == u"user"_s
		   && sesBModel->index(r, 0).data(refgui::session::ConversationModel::SourceRole).toString() == u"peer"_s
		   && sesBModel->index(r, 0).data(refgui::session::ConversationModel::SenderIdRole).toString() == u"ses_a"_s)
		{
			peerModelRow = r;
			break;
		}
	}
	QVERIFY(peerModelRow >= 0);
	QVERIFY(!sesBModel->index(peerModelRow, 0).data(refgui::session::ConversationModel::ExpandedRole).toBool());
	QTRY_VERIFY([&] {
		peerBlock = findUserBlockBySender(u"peer"_s, u"ses_a"_s);
		peerSenderLink = peerBlock ? findByName(peerBlock, u"sessionMessageSenderLink"_s) : nullptr;
		return peerBlock != nullptr && peerSenderLink != nullptr;
	}());
	f.stub.clearRangeRequests();
	const int attachBefore = countAttachTo(u"ses_a"_s);
	clickInChat(peerSenderLink, QPointF(peerSenderLink->width() / 2.0, peerSenderLink->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	QCOMPARE(countAttachTo(u"ses_a"_s), attachBefore + 1);
	QVERIFY(!sesBModel->index(peerModelRow, 0).data(refgui::session::ConversationModel::ExpandedRole).toBool());
	QTRY_VERIFY(!f.stub.rangeRequests().isEmpty());
	QTRY_COMPARE(f.workspace->current()->loadedStart(), 0);
	QTRY_COMPARE(chatView->property("sessionId").toString(), u"ses_a"_s);
	QTRY_VERIFY(!chatView->property("following").toBool());
	const int oldSendRow = f.workspace->current()->firstRowForSeq(2);
	QVERIFY(oldSendRow >= 0);
	QTRY_VERIFY([&] {
		QQuickItem* rowItem = nullptr;
		QMetaObject::invokeMethod(chatView, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, rowItem), Q_ARG(int, oldSendRow));
		if(rowItem == nullptr)
		{
			return false;
		}
		const qreal cy = chatView->property("contentY").toReal();
		return rowItem->y() + rowItem->height() >= cy && rowItem->y() <= cy + chatView->height();
	}());
	// 4. Old session outside top-200 history cache is resolved on demand via resolve_sessions, while ses_missing remains non-clickable.
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QTRY_COMPARE(chatView->property("sessionId").toString(), u"ses_b"_s);
	QQuickItem* oldPeerBlock = nullptr;
	QQuickItem* sendOldBlock = nullptr;
	QTRY_VERIFY([&] {
		oldPeerBlock = findUserBlockBySender(u"peer"_s, u"ses_old_hist"_s);
		sendOldBlock = findToolBlockByCallId(u"c_send_old"_s);
		missingPeerBlock = findUserBlockBySender(u"peer"_s, u"ses_missing"_s);
		return oldPeerBlock != nullptr && sendOldBlock != nullptr && missingPeerBlock != nullptr;
	}());
	QTRY_VERIFY(oldPeerBlock->property("hasSessionLink").toBool());
	QVERIFY(!missingPeerBlock->property("hasSessionLink").toBool());
	if(!sendOldBlock->property("open").toBool())
	{
		QVERIFY(QMetaObject::invokeMethod(sendOldBlock, "toggleExpanded"));
	}
	QTRY_VERIFY(sendOldBlock->property("open").toBool() && !sendOldBlock->property("folding").toBool());
	QQuickItem* sendOldBody = findByTypePrefix(sendOldBlock, "SessionBody_QMLTYPE");
	QQuickItem* sendOldLink = findByName(sendOldBlock, u"sessionToolTargetLink"_s);
	QVERIFY(sendOldBody && sendOldLink);
	QTRY_VERIFY(sendOldBody->property("hasTargetLink").toBool());
	const auto hasResolveQuery = [&f](const QString& target) {
		return std::ranges::any_of(f.fake.requests(), [&target](const QJsonObject& req) {
			return req.value(u"op"_s).toString() == u"resolve_sessions"_s
			       && req.value(u"queries"_s).toArray().contains(target);
		});
	};
	QTRY_VERIFY(hasResolveQuery(u"ses_old_hist"_s));
	QTRY_VERIFY(hasResolveQuery(u"ses_missing"_s));
	QVERIFY(!missingPeerBlock->property("hasSessionLink").toBool());
	const qsizetype resolveRequestsBeforeWait = std::ranges::count_if(f.fake.requests(), [](const QJsonObject& req) {
		return req.value(u"op"_s).toString() == u"resolve_sessions"_s;
	});
	QTest::qWait(200);
	const qsizetype resolveRequestsAfterWait = std::ranges::count_if(f.fake.requests(), [](const QJsonObject& req) {
		return req.value(u"op"_s).toString() == u"resolve_sessions"_s;
	});
	QCOMPARE(resolveRequestsAfterWait, resolveRequestsBeforeWait);
	clickInChat(sendOldLink, QPointF(sendOldLink->width() / 2.0, sendOldLink->height() / 2.0));
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_COMPARE(f.workspace->currentId(), u"ses_old_hist"_s);
	QTRY_COMPARE(chatView->property("sessionId").toString(), u"ses_old_hist"_s);
	QTRY_VERIFY(!chatView->property("following").toBool());
	const int oldTargetRow = f.workspace->current()->firstRowForSeq(0);
	QVERIFY(oldTargetRow >= 0);
	QTRY_VERIFY([&] {
		QQuickItem* rowItem = nullptr;
		QMetaObject::invokeMethod(chatView, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, rowItem), Q_ARG(int, oldTargetRow));
		if(rowItem == nullptr)
		{
			return false;
		}
		const qreal cy = chatView->property("contentY").toReal();
		return rowItem->y() + rowItem->height() >= cy && rowItem->y() <= cy + chatView->height();
	}());
	QVERIFY2(warningSpy.isEmpty(), "Session message fold/rich/jump emitted QML warnings");
}

void TestMainWindow::queueStripScrollsManyRowsWithoutDelegateHeightTwitch()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 700);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	// Send enough queued prompts to exceed both queueMaxRows (4) and ListView's default cacheBuffer (320px).
	constexpr int TotalRows = 24;
	QJsonArray queuedMessages;
	for(int i = 0; i < TotalRows; ++i)
	{
		queuedMessages.append(QJsonObject{{u"id"_s, u"q_%1"_s.arg(i)},
		                                  {u"role"_s, u"user"_s},
		                                  {u"time"_s, 100 + i},
		                                  {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
		                                  {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s},
		                                                                      {u"text"_s, u"Queued prompt %1"_s.arg(i)},
		                                                                      {u"time"_s, 100 + i}}}}});
	}
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"queue"_s}, {u"messages"_s, queuedMessages}}}});
	QTRY_COMPARE(f.workspace->current()->composer()->queueCount(), TotalRows);

	QQuickItem* queueStrip = findByTypePrefix(window->contentItem(), "QueueStrip");
	QVERIFY(queueStrip);
	QQuickItem* list = findByTypePrefix(queueStrip, "QQuickListView");
	QVERIFY(list);

	const int rowHeight = queueStrip->property("queueRowHeight").toInt();
	const int maxRows = queueStrip->property("queueMaxRows").toInt();
	QVERIFY(rowHeight > 0);
	QVERIFY(maxRows > 0);
	const qreal expectedContentHeight = static_cast<qreal>(TotalRows * rowHeight);
	const qreal viewportHeight = static_cast<qreal>(maxRows * rowHeight);
	const qreal maxY = expectedContentHeight - viewportHeight;

	auto collectQueueRows = [](QQuickItem* listView) {
		QList<QQuickItem*> rows;
		auto* content = listView->property("contentItem").value<QQuickItem*>();
		if(content == nullptr)
		{
			return rows;
		}
		for(QQuickItem* child : content->childItems())
		{
			if(QByteArray(child->metaObject()->className()).startsWith("QueueRow"))
			{
				rows.append(child);
			}
		}
		return rows;
	};
	auto itemAt = [list](int index) -> QQuickItem* {
		QQuickItem* row = nullptr;
		QMetaObject::invokeMethod(list, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, row), Q_ARG(int, index));
		return row;
	};

	// Wait for the initial strip expansion and onAdd entrance animations to settle.
	QTRY_COMPARE(qRound(queueStrip->height()), maxRows * rowHeight);
	QTRY_COMPARE(qRound(list->height()), maxRows * rowHeight);
	QTRY_VERIFY(list->property("interactive").toBool());
	QTRY_VERIFY(qAbs(list->property("contentHeight").toReal() - expectedContentHeight) <= 0.5);
	QTRY_VERIFY([&] {
		const QList<QQuickItem*> rows = collectQueueRows(list);
		if(rows.isEmpty())
		{
			return false;
		}
		for(QQuickItem* row : rows)
		{
			if(qAbs(row->height() - static_cast<qreal>(rowHeight)) > 0.5
			   || !qFuzzyCompare(row->property("heightScale").toReal(), 1.0))
			{
				return false;
			}
		}
		return true;
	}());

	auto verifyAllMaterializedRowsFullHeight = [&](qreal expectedY, int expectedIndex) {
		QVERIFY2(qAbs(list->property("contentY").toReal() - expectedY) <= 0.5,
		         qPrintable(u"contentY drifted from %1 to %2"_s.arg(expectedY).arg(list->property("contentY").toReal())));
		QVERIFY2(qAbs(list->property("originY").toReal()) <= 0.5,
		         qPrintable(u"originY shifted to %1"_s.arg(list->property("originY").toReal())));
		QVERIFY2(qAbs(list->property("contentHeight").toReal() - expectedContentHeight) <= 0.5,
		         qPrintable(u"contentHeight twitched from %1 to %2"_s.arg(expectedContentHeight)
		                        .arg(list->property("contentHeight").toReal())));
		QQuickItem* targetRow = itemAt(expectedIndex);
		QVERIFY2(targetRow != nullptr, qPrintable(u"expected delegate %1 to be materialized"_s.arg(expectedIndex)));
		const QList<QQuickItem*> rows = collectQueueRows(list);
		QVERIFY(!rows.isEmpty());
		for(QQuickItem* row : rows)
		{
			QVERIFY2(qAbs(row->height() - static_cast<qreal>(rowHeight)) <= 0.5,
			         qPrintable(u"QueueRow index=%1 height=%2 expected=%3"_s.arg(row->property("index").toInt())
			                        .arg(row->height())
			                        .arg(rowHeight)));
			QVERIFY2(qFuzzyCompare(row->property("heightScale").toReal(), 1.0),
			         qPrintable(u"QueueRow index=%1 heightScale=%2"_s.arg(row->property("index").toInt())
			                        .arg(row->property("heightScale").toReal())));
			QVERIFY2(qFuzzyCompare(row->property("enterOpacity").toReal(), 1.0),
			         qPrintable(u"QueueRow index=%1 enterOpacity=%2"_s.arg(row->property("index").toInt())
			                        .arg(row->property("enterOpacity").toReal())));
		}
	};

	// Scroll down past cacheBuffer so later delegates are dynamically created and top delegates are evicted.
	const QList<qreal> downStops = {rowHeight * 4.0, rowHeight * 10.0, rowHeight * 16.0, maxY};
	for(const qreal targetY : downStops)
	{
		list->setProperty("contentY", targetY);
		const int expectedIndex = qRound(targetY / rowHeight);
		QTRY_VERIFY_WITH_TIMEOUT(itemAt(expectedIndex) != nullptr, 1000);
		verifyAllMaterializedRowsFullHeight(targetY, expectedIndex);
		if(QTest::currentTestFailed())
		{
			return;
		}
		QTest::qWait(20);
		verifyAllMaterializedRowsFullHeight(targetY, expectedIndex);
		if(QTest::currentTestFailed())
		{
			return;
		}
	}

	// Confirm row 0 was actually evicted at the bottom so scrolling back up re-instantiates it.
	QTRY_VERIFY(itemAt(0) == nullptr);

	// Scroll back up to top: re-materialized top delegates must start at full rowHeight without twitching.
	const QList<qreal> upStops = {rowHeight * 12.0, rowHeight * 6.0, rowHeight * 2.0, 0.0};
	for(const qreal targetY : upStops)
	{
		list->setProperty("contentY", targetY);
		const int expectedIndex = qRound(targetY / rowHeight);
		QTRY_VERIFY_WITH_TIMEOUT(itemAt(expectedIndex) != nullptr, 1000);
		verifyAllMaterializedRowsFullHeight(targetY, expectedIndex);
		if(QTest::currentTestFailed())
		{
			return;
		}
		QTest::qWait(20);
		verifyAllMaterializedRowsFullHeight(targetY, expectedIndex);
		if(QTest::currentTestFailed())
		{
			return;
		}
	}

	QVERIFY2(warningSpy.isEmpty(), "Scrolling QueueStrip with >4 rows emitted QML warnings");
}

void TestMainWindow::updateDialogSidebarBadgeSettingsAndConfigUpdateSectionWorkWithoutWarnings()
{
	MainFixture f;
	f.workspace->setQuitOnUpdateApplying(false);
	const QJsonObject rel25{{u"tag"_s, u"v0.25.0"_s},
	                        {u"name"_s, u"ref v0.25.0"_s},
	                        {u"body"_s, u"## What's New\n\n- Built-in updater\n\n```sh\nref --version\n```"_s},
	                        {u"published_at"_s, u"2026-12-10T10:00:00Z"_s},
	                        {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.25.0"_s},
	                        {u"prerelease"_s, false},
	                        {u"is_current"_s, false},
	                        {u"has_matching_asset"_s, true}};
	const QJsonObject rel24{{u"tag"_s, u"v0.24.0"_s},
	                        {u"name"_s, u"ref v0.24.0"_s},
	                        {u"body"_s, u"Initial baseline"_s},
	                        {u"published_at"_s, u"2026-11-20T10:00:00Z"_s},
	                        {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/v0.24.0"_s},
	                        {u"prerelease"_s, false},
	                        {u"is_current"_s, true},
	                        {u"has_matching_asset"_s, true}};
	f.stub.setReleasesCatalog({rel25, rel24});
	f.stub.setReleaseNotes(u"v0.25.0"_s, rel25);
	f.stub.setReleaseNotes(u"v0.24.0"_s, rel24);
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	refgui::mermaid::MermaidService mermaidService;
	refgui::math::MathService mathService;
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);
	engine.addImageProvider(u"math"_s, new refgui::math::MathImageProvider(&mathService));
	engine.rootContext()->setContextProperty(u"MathRenderer"_s, &mathService);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	const auto clickCenter = [&](QQuickItem* item) {
		const QPoint pt = item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint();
		QTest::mouseMove(window, pt);
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pt);
	};

	// Sidebar update badge starts hidden, then appears when UpdateStatusFrame announces a newer release.
	auto* sidebarBadge = findByName(window->contentItem(), u"sidebarUpdateButton"_s);
	QVERIFY(sidebarBadge != nullptr);
	QVERIFY(!sidebarBadge->isVisible());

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
	f.stub.setUpdateStatus(availableStatus);
	f.stub.pushUpdateStatus(availableStatus);
	QTRY_VERIFY(sidebarBadge->isVisible());

	// SettingsDialog displays the Updates section and summary.
	f.workspace->openDialog(u"settings"_s);
	QTRY_VERIFY(findByName(window->contentItem(), u"settingsUpdateRow"_s) != nullptr);
	auto* settingsSummary = findByName(window->contentItem(), u"settingsUpdateSummary"_s);
	QVERIFY(settingsSummary != nullptr);
	QVERIFY(settingsSummary->property("text").toString().contains(u"0.25.0"_s));
	QVERIFY(findByName(window->contentItem(), u"settingsCheckUpdateButton"_s) != nullptr);
	QVERIFY(findByName(window->contentItem(), u"settingsOpenUpdateDialogButton"_s) != nullptr);
	auto* settingsCheckBtn = findByName(window->contentItem(), u"settingsCheckUpdateButton"_s);
	QVERIFY(settingsCheckBtn != nullptr);
	QCOMPARE(settingsCheckBtn->property("text").toString(), u"Check"_s);
	QJsonObject checkingStatus = availableStatus;
	checkingStatus[u"phase"_s] = u"checking"_s;
	f.stub.pushUpdateStatus(checkingStatus);
	QTRY_COMPARE(settingsCheckBtn->property("text").toString(), u"Checking…"_s);
	f.stub.pushUpdateStatus(availableStatus);
	QTRY_COMPARE(settingsCheckBtn->property("text").toString(), u"Check"_s);

	// UpdateDialog renders status topbar, full left release catalog, on-demand right RichContent notes, and direct apply.
	f.workspace->openDialog(u"update"_s);
	QQuickItem* updateDialog = nullptr;
	QQuickItem* updatePanel = nullptr;
	QTRY_VERIFY([&] {
		updateDialog = findByName(window->contentItem(), u"updateDialog"_s);
		updatePanel = updateDialog ? findByName(updateDialog, u"updateDialogPanel"_s) : nullptr;
		return updateDialog != nullptr && updatePanel != nullptr
		       && updatePanel->property("shown").toBool()
		       && qFuzzyCompare(updatePanel->scale(), 1.0)
		       && qFuzzyCompare(updatePanel->property("dropOffset").toReal() + 1.0, 1.0);
	}());
	QTRY_COMPARE(f.workspace->releases().size(), 2);
	QQuickItem* catalogItem25 = nullptr;
	QQuickItem* catalogItem24 = nullptr;
	QTRY_VERIFY([&] {
		catalogItem25 = findByName(window->contentItem(), u"releaseCatalogItem_v0.25.0"_s);
		catalogItem24 = findByName(window->contentItem(), u"releaseCatalogItem_v0.24.0"_s);
		return catalogItem25 != nullptr && catalogItem25->isVisible() && catalogItem25->height() > 0.0
		       && catalogItem24 != nullptr && catalogItem24->isVisible() && catalogItem24->height() > 0.0;
	}());
	auto* selectedRichContent = findByName(window->contentItem(), u"updateSelectedRichContent"_s);
	auto* checkBtn = findByName(window->contentItem(), u"updateCheckButton"_s);
	auto* applyBtn = findByName(window->contentItem(), u"updateApplyButton"_s);
	auto* prereleaseSwitch = findByName(window->contentItem(), u"updatePrereleaseSwitch"_s);
	QVERIFY(selectedRichContent != nullptr);
	QVERIFY(checkBtn != nullptr);
	QVERIFY(applyBtn != nullptr);
	QVERIFY(prereleaseSwitch != nullptr);
	QCOMPARE(findByName(window->contentItem(), u"updateLoadMoreButton"_s), nullptr);
	QTRY_COMPARE(updateDialog->property("selectedTag").toString(), u"v0.24.0"_s); // isCurrent is v0.24.0
	auto* progressSection = findByName(updateDialog, u"updateProgressSection"_s);
	QVERIFY(progressSection != nullptr);
	QVERIFY(!progressSection->isVisible());
	f.stub.pushUpdateStatus(checkingStatus);
	QTRY_COMPARE(checkBtn->property("text").toString(), u"Checking…"_s);
	QVERIFY(!progressSection->isVisible());
	f.stub.pushUpdateStatus(availableStatus);
	QTRY_COMPARE(checkBtn->property("text").toString(), u"Check for updates"_s);
	QTRY_VERIFY(selectedRichContent->isVisible() && selectedRichContent->height() > 0.0);
	QTRY_VERIFY(findItem(selectedRichContent, [](QQuickItem* item) {
		if(!QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE"))
		{
			return false;
		}
		auto* docWrap = item->property("textDocument").value<QQuickTextDocument*>();
		return docWrap && docWrap->textDocument() && docWrap->textDocument()->toPlainText().contains(u"Initial baseline"_s);
	}) != nullptr);

	// Clicking v0.25.0 fetches its release notes on demand and updates RichContent cleanly.
	clickCenter(catalogItem25);
	QTRY_COMPARE(updateDialog->property("selectedTag").toString(), u"v0.25.0"_s);
	QTRY_VERIFY(findItem(selectedRichContent, [](QQuickItem* item) {
		if(!QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE"))
		{
			return false;
		}
		auto* docWrap = item->property("textDocument").value<QQuickTextDocument*>();
		return docWrap && docWrap->textDocument() && docWrap->textDocument()->toPlainText().contains(u"Built-in updater"_s);
	}) != nullptr);
	// Clicking Update now triggers apply_update directly with no confirmation banner.
	QVERIFY(applyBtn->isVisible() && applyBtn->isEnabled());
	clickCenter(applyBtn);
	QCOMPARE(findByName(window->contentItem(), u"updateWorkingConfirmBanner"_s), nullptr);
	QTRY_VERIFY([&] {
		for(const QJsonObject& req : f.stub.updateRequests())
		{
			if(req.value(u"op"_s).toString() == u"apply_update"_s)
			{
				return true;
			}
		}
		return false;
	}());
	QTRY_VERIFY(progressSection->isVisible());

	// Auto-opened UpdateDialog renders the post-update green pill compactly next to the dialog title.
	f.workspace->closeDialog();
	QTRY_COMPARE(findByName(window->contentItem(), u"updateDialog"_s), nullptr);
	f.workspace->openDialog(u"update"_s, {{u"autoOpened"_s, true}, {u"fromVersion"_s, u"0.24.0"_s}});
	QQuickItem* postUpdateDialog = nullptr;
	QTRY_VERIFY([&] {
		postUpdateDialog = findByName(window->contentItem(), u"updateDialog"_s);
		return postUpdateDialog != nullptr;
	}());
	auto* updatedPill = findByName(postUpdateDialog, u"updateJustUpdatedBanner"_s);
	QVERIFY(updatedPill != nullptr);
	QTRY_VERIFY(updatedPill->isVisible() && updatedPill->height() <= 24.0 && updatedPill->width() > 20.0);

	// ConfigDialog General section exposes update.check, update.prerelease, and update.auto_download.
	f.workspace->openDialog(u"config"_s);
	QTRY_VERIFY(!f.workspace->configEditor()->isLoading() && f.workspace->configEditor()->revision() >= 0);
	QTRY_VERIFY(findByName(window->contentItem(), u"generalUpdateCheckSelect"_s) != nullptr);
	auto* updateCheckSelect = findByName(window->contentItem(), u"generalUpdateCheckSelect"_s);
	auto* updatePrereleaseSwitch = findByName(window->contentItem(), u"generalUpdatePrereleaseSwitch"_s);
	auto* updateAutoDownloadSwitch = findByName(window->contentItem(), u"generalUpdateAutoDownloadSwitch"_s);
	QVERIFY(updateCheckSelect != nullptr);
	QVERIFY(updatePrereleaseSwitch != nullptr);
	QVERIFY(updateAutoDownloadSwitch != nullptr);
	f.workspace->configEditor()->setStringAt({u"update"_s, u"check"_s}, u"manual"_s);
	f.workspace->configEditor()->setValueAt({u"update"_s, u"prerelease"_s}, true);
	f.workspace->configEditor()->setValueAt({u"update"_s, u"auto_download"_s}, true);
	QVERIFY(f.workspace->configEditor()->isDirty());
	QTRY_COMPARE(updateCheckSelect->property("value").toString(), u"manual"_s);
	QTRY_COMPARE(updatePrereleaseSwitch->property("checked").toBool(), true);
	QTRY_COMPARE(updateAutoDownloadSwitch->property("checked").toBool(), true);

	// UpdateApplyingFrame bypasses the dirty-config close guard so the window exits silently for relaunch.
	const QByteArray prevStateDir = qgetenv("REF_STATE_DIR");
	qputenv("REF_STATE_DIR", f.dir.path().toUtf8());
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
	f.stub.pushUpdateApplying(u"0.24.0"_s, u"0.25.0"_s, true);
	QTRY_VERIFY(f.workspace->isUpdateApplying());
	QVERIFY(window->close());
	QVERIFY2(warningSpy.isEmpty(), "Updater UI (Sidebar/Settings/UpdateDialog/ConfigDialog) emitted QML warnings");
}

void TestMainWindow::updateDialogCatalogOnDemandNotesPrereleaseAndPills()
{
	MainFixture f;
	f.workspace->setQuitOnUpdateApplying(false);

	const auto makeRelease = [](const QString& tag, bool prerelease, bool isCurrent, const QString& publishedAt, const QString& body) {
		return QJsonObject{{u"tag"_s, tag},
		                   {u"name"_s, u"ref "_s + tag},
		                   {u"body"_s, body},
		                   {u"published_at"_s, publishedAt},
		                   {u"html_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/"_s + tag},
		                   {u"prerelease"_s, prerelease},
		                   {u"is_current"_s, isCurrent},
		                   {u"has_matching_asset"_s, true}};
	};
	const auto makeStatus = [](const QString& currentVersion, const QString& latestTag) {
		return QJsonObject{{u"current_version"_s, currentVersion},
		                   {u"is_release_build"_s, true},
		                   {u"release_target"_s, u"x86_64-unknown-linux-gnu"_s},
		                   {u"latest_version"_s, latestTag.startsWith(u'v') ? latestTag.sliced(1) : latestTag},
		                   {u"latest_tag"_s, latestTag},
		                   {u"latest_url"_s, u"https://github.com/GDNDZZK/ref/releases/tag/"_s + latestTag},
		                   {u"latest_prerelease"_s, false},
		                   {u"has_update"_s, false},
		                   {u"can_apply_update"_s, true},
		                   {u"phase"_s, u"idle"_s},
		                   {u"downloaded_bytes"_s, 0}};
	};

	const QString recentIso = QDateTime::currentDateTimeUtc().addSecs(-120).toString(Qt::ISODate);
	QJsonArray preCatalog;
	const auto addPre = [&](const QString& tag, bool prerelease, bool isCurrent, const QString& publishedAt, const QString& body) {
		const QJsonObject rel = makeRelease(tag, prerelease, isCurrent, publishedAt, body);
		preCatalog.append(rel);
		f.stub.setReleaseNotes(tag, rel);
	};
	addPre(u"v0.2.7-rc.8"_s, true, false, recentIso, u"Newest rc release"_s);
	addPre(u"v0.2.7-rc.7"_s, true, true, u"2026-12-12T10:15:30Z"_s, u"Current rc release"_s);
	addPre(u"v0.2.6"_s, false, false, u"2026-12-01T08:00:00Z"_s, u"Stable 0.2.6"_s);
	for(int i = 5; i >= 0; --i)
	{
		addPre(u"v0.2.%1"_s.arg(i), false, false, u"2026-11-%1T08:00:00Z"_s.arg(10 + i, 2, 10, u'0'), u"Older release"_s);
	}
	for(int i = 9; i >= 4; --i)
	{
		addPre(u"v0.1.%1"_s.arg(i), false, false, u"2026-10-%1T08:00:00Z"_s.arg(10 + i, 2, 10, u'0'), u"Older 0.1 release"_s);
	}
	QJsonArray stableCatalog;
	const auto addStable = [&](const QString& tag, const QString& publishedAt, const QString& body) {
		const QJsonObject rel = makeRelease(tag, false, false, publishedAt, body);
		stableCatalog.append(rel);
		f.stub.setReleaseNotes(tag, rel);
	};
	addStable(u"v0.2.6"_s, u"2026-12-01T08:00:00Z"_s, u"Stable 0.2.6"_s);
	addStable(u"v0.2.5"_s, u"2026-11-15"_s, u"Date-only stable"_s);
	addStable(u"v0.2.4"_s, u"2026-11-01T08:00:00Z"_s, u"Stable 0.2.4"_s);

	f.stub.setReleasesCatalogForFilter(true, preCatalog);
	f.stub.setReleasesCatalogForFilter(false, stableCatalog);
	const QJsonObject prereleaseStatus = makeStatus(u"0.2.7-rc.7"_s, u"v0.2.6"_s);
	f.stub.setUpdateStatus(prereleaseStatus);
	f.stub.pushUpdateStatus(prereleaseStatus);
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7-rc.7"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	refgui::mermaid::MermaidService mermaidService;
	refgui::math::MathService mathService;
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);
	engine.addImageProvider(u"math"_s, new refgui::math::MathImageProvider(&mathService));
	engine.rootContext()->setContextProperty(u"MathRenderer"_s, &mathService);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	const auto clickCenter = [&](QQuickItem* item) {
		const QPoint pt = item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint();
		QTest::mouseMove(window, pt);
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pt);
	};
	const auto countRequests = [&](const QString& op) {
		int count = 0;
		for(const QJsonObject& req : f.stub.updateRequests())
		{
			if(req.value(u"op"_s).toString() == op)
				++count;
		}
		return count;
	};
	const auto waitUpdateDialog = [&](QQuickItem*& dlg) {
		dlg = nullptr;
		QTRY_VERIFY([&] {
			dlg = findByName(window->contentItem(), u"updateDialog"_s);
			QQuickItem* panel = dlg ? findByName(dlg, u"updateDialogPanel"_s) : nullptr;
			return dlg != nullptr && panel != nullptr
			       && panel->property("shown").toBool()
			       && qFuzzyCompare(panel->scale(), 1.0)
			       && qFuzzyCompare(panel->property("dropOffset").toReal() + 1.0, 1.0);
		}());
	};

	// 1) Opening UpdateDialog on a prerelease build defaults switch ON, loads full catalog via summary_only, and fetches notes on demand.
	f.stub.clearUpdateRequests();
	f.workspace->openDialog(u"update"_s);
	QQuickItem* updateDialog = nullptr;
	waitUpdateDialog(updateDialog);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(f.workspace->releases().size(), preCatalog.size());
	QCOMPARE(countRequests(u"list_releases"_s), 1);
	auto* prereleaseSwitch = findByName(updateDialog, u"updatePrereleaseSwitch"_s);
	auto* catalogList = findByName(updateDialog, u"updateCatalogList"_s);
	auto* checkBtn = findByName(updateDialog, u"updateCheckButton"_s);
	auto* detailDateText = findByName(updateDialog, u"updateSelectedDateText"_s);
	auto* selectedRichContent = findByName(updateDialog, u"updateSelectedRichContent"_s);
	QVERIFY(prereleaseSwitch && catalogList && checkBtn && detailDateText && selectedRichContent);
	QCOMPARE(findByName(updateDialog, u"updateLoadMoreButton"_s), nullptr);
	QVERIFY(prereleaseSwitch->property("checked").toBool());
	QTRY_COMPARE(updateDialog->property("selectedTag").toString(), u"v0.2.7-rc.7"_s);
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QCOMPARE(f.workspace->releaseDetailTag(), u"v0.2.7-rc.7"_s);
	QTRY_VERIFY(findItem(selectedRichContent, [](QQuickItem* item) {
		if(!QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE"))
		{
			return false;
		}
		auto* docWrap = item->property("textDocument").value<QQuickTextDocument*>();
		return docWrap && docWrap->textDocument() && docWrap->textDocument()->toPlainText().contains(u"Current rc release"_s);
	}) != nullptr);
	const QString dateFormat = QCoreApplication::translate("Format", "MMM d, yyyy");
	const QDateTime rc7Local = QDateTime::fromString(u"2026-12-12T10:15:30Z"_s, Qt::ISODate).toLocalTime();
	const QString expectedRc7Date = QLocale().toString(rc7Local.date(), dateFormat) + u' ' + rc7Local.time().toString(u"HH:mm:ss"_s);
	QTRY_COMPARE(detailDateText->property("text").toString(), expectedRc7Date);

	// Verify Latest on index 0 (prerelease) and Stable pill on non-prerelease item.
	QQuickItem* itemRc8 = nullptr;
	QQuickItem* itemStable26 = nullptr;
	QTRY_VERIFY([&] {
		itemRc8 = findByName(catalogList, u"releaseCatalogItem_v0.2.7-rc.8"_s);
		itemStable26 = findByName(catalogList, u"releaseCatalogItem_v0.2.6"_s);
		return itemRc8 != nullptr && itemStable26 != nullptr && itemRc8->isVisible() && itemStable26->isVisible();
	}());
	auto* rc8LatestPill = findByName(itemRc8, u"releaseCatalogPillLatest"_s);
	auto* rc8PrePill = findByName(itemRc8, u"releaseCatalogPillPrerelease"_s);
	auto* rc8StablePill = findByName(itemRc8, u"releaseCatalogPillStable"_s);
	auto* rc8DateText = findByName(itemRc8, u"releaseCatalogDateText"_s);
	QVERIFY(rc8LatestPill && rc8PrePill && rc8StablePill && rc8DateText);
	QVERIFY(rc8LatestPill->isVisible());
	QVERIFY(rc8PrePill->isVisible());
	QVERIFY(!rc8StablePill->isVisible());
	QVERIFY(rc8DateText->property("text").toString().contains(u"ago"_s));
	auto* stable26LatestPill = findByName(itemStable26, u"releaseCatalogPillLatest"_s);
	auto* stable26PrePill = findByName(itemStable26, u"releaseCatalogPillPrerelease"_s);
	auto* stable26StablePill = findByName(itemStable26, u"releaseCatalogPillStable"_s);
	QVERIFY(stable26LatestPill && stable26PrePill && stable26StablePill);
	QVERIFY(!stable26LatestPill->isVisible());
	QVERIFY(!stable26PrePill->isVisible());
	QVERIFY(stable26StablePill->isVisible());

	// 2) Manual Check for updates respects current prerelease switch and force-reloads catalog.
	f.stub.clearUpdateRequests();
	clickCenter(checkBtn);
	QTRY_VERIFY([&] {
		for(const QJsonObject& req : f.stub.updateRequests())
		{
			if(req.value(u"op"_s).toString() == u"check_update"_s)
			{
				return req.value(u"include_prerelease"_s).toBool();
			}
		}
		return false;
	}());
	QTRY_VERIFY(!f.workspace->updateBusy());
	QTRY_COMPARE(countRequests(u"list_releases"_s), 1);
	QTRY_VERIFY(!f.workspace->releasesLoading());
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());

	// 3) Toggling prerelease OFF forces catalog reload, selects newest stable (list[0]), and fetches notes + supports error retry.
	clickCenter(prereleaseSwitch);
	QTRY_VERIFY(!f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(f.workspace->releases().size(), stableCatalog.size());
	QTRY_COMPARE(updateDialog->property("selectedTag").toString(), u"v0.2.6"_s);
	auto* detailStablePill = findByName(updateDialog, u"updateSelectedStablePill"_s);
	QVERIFY(detailStablePill != nullptr && detailStablePill->isVisible());
	QQuickItem* stableTopItem = nullptr;
	QQuickItem* stableDateOnlyItem = nullptr;
	QQuickItem* stable24Item = nullptr;
	QTRY_VERIFY([&] {
		stableTopItem = findByName(catalogList, u"releaseCatalogItem_v0.2.6"_s);
		stableDateOnlyItem = findByName(catalogList, u"releaseCatalogItem_v0.2.5"_s);
		stable24Item = findByName(catalogList, u"releaseCatalogItem_v0.2.4"_s);
		return stableTopItem != nullptr && stableDateOnlyItem != nullptr && stable24Item != nullptr
		       && stableTopItem->isVisible() && stableDateOnlyItem->isVisible() && stable24Item->isVisible();
	}());
	QVERIFY(findByName(stableTopItem, u"releaseCatalogPillLatest"_s)->isVisible());
	QVERIFY(findByName(stableTopItem, u"releaseCatalogPillStable"_s)->isVisible());
	clickCenter(stableDateOnlyItem);
	QTRY_COMPARE(updateDialog->property("selectedTag").toString(), u"v0.2.5"_s);
	QTRY_COMPARE(detailDateText->property("text").toString(), QLocale().toString(QDate(2026, 11, 15), dateFormat));

	f.stub.setReleaseNotesError(u"v0.2.4"_s, u"Temporary release fetch error"_s);
	clickCenter(stable24Item);
	QTRY_COMPARE(updateDialog->property("selectedTag").toString(), u"v0.2.4"_s);
	auto* detailErrNotice = findByName(updateDialog, u"updateDetailErrorNotice"_s);
	auto* detailRetryBtn = findByName(updateDialog, u"updateDetailRetryButton"_s);
	QVERIFY(detailErrNotice && detailRetryBtn);
	QTRY_VERIFY(detailErrNotice->isVisible());
	QVERIFY(!selectedRichContent->isVisible());
	f.stub.setReleaseNotesError(u"v0.2.4"_s, {});
	clickCenter(detailRetryBtn);
	QTRY_VERIFY(!detailErrNotice->isVisible());
	QTRY_VERIFY(selectedRichContent->isVisible());
	QTRY_VERIFY(findItem(selectedRichContent, [](QQuickItem* item) {
		if(!QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE"))
		{
			return false;
		}
		auto* docWrap = item->property("textDocument").value<QQuickTextDocument*>();
		return docWrap && docWrap->textDocument() && docWrap->textDocument()->toPlainText().contains(u"Stable 0.2.4"_s);
	}) != nullptr);

	// 4) Reopening UpdateDialog preserves loaded filter and reuses cached catalog while still fetching notes fresh.
	f.workspace->closeDialog();
	QTRY_COMPARE(findByName(window->contentItem(), u"updateDialog"_s), nullptr);
	f.stub.clearUpdateRequests();
	f.workspace->openDialog(u"update"_s);
	waitUpdateDialog(updateDialog);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(updateDialog->property("selectedTag").toString(), u"v0.2.6"_s);
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QCOMPARE(countRequests(u"list_releases"_s), 0); // cached catalog reused
	QCOMPARE(countRequests(u"get_release_notes"_s), 1); // single release notes never cached

	f.workspace->closeDialog();
	QTRY_COMPARE(findByName(window->contentItem(), u"updateDialog"_s), nullptr);
	f.stub.clearUpdateRequests();
	f.workspace->openDialog(u"update"_s);
	waitUpdateDialog(updateDialog);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QCOMPARE(countRequests(u"list_releases"_s), 0); // cached catalog reused
	QCOMPARE(countRequests(u"get_release_notes"_s), 1); // single release notes never cached

	// 5) Stable (0.2.7) and dev (0.2.7-dev) builds default prerelease switch OFF.
	f.workspace->closeDialog();
	QTRY_COMPARE(findByName(window->contentItem(), u"updateDialog"_s), nullptr);
	const QJsonObject stableStatus = makeStatus(u"0.2.7"_s, u"v0.2.6"_s);
	f.stub.setUpdateStatus(stableStatus);
	f.stub.pushUpdateStatus(stableStatus);
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7"_s);
	QTRY_VERIFY(!f.workspace->releases().isEmpty());
	f.workspace->reloadConfig();
	QTRY_VERIFY(f.workspace->releases().isEmpty());
	f.workspace->openDialog(u"update"_s);
	waitUpdateDialog(updateDialog);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!f.workspace->releasesIncludePrerelease());
	QTRY_COMPARE(updateDialog->property("selectedTag").toString(), u"v0.2.6"_s);
	// Stable build with update.prerelease = true on server syncs switch ON in one fetch.
	f.workspace->closeDialog();
	QTRY_COMPARE(findByName(window->contentItem(), u"updateDialog"_s), nullptr);
	f.stub.setDefaultReleasesIncludePrerelease(true);
	QTRY_VERIFY(!f.workspace->releases().isEmpty());
	f.workspace->reloadConfig();
	QTRY_VERIFY(f.workspace->releases().isEmpty());
	f.workspace->openDialog(u"update"_s);
	waitUpdateDialog(updateDialog);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(f.workspace->releasesIncludePrerelease());
	f.stub.setDefaultReleasesIncludePrerelease(false);

	f.workspace->closeDialog();
	QTRY_COMPARE(findByName(window->contentItem(), u"updateDialog"_s), nullptr);
	const QJsonObject devStatus = makeStatus(u"0.2.7-dev"_s, u"v0.2.6"_s);
	f.stub.setUpdateStatus(devStatus);
	f.stub.pushUpdateStatus(devStatus);
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7-dev"_s);
	QTRY_VERIFY(!f.workspace->releases().isEmpty());
	f.workspace->reloadConfig();
	QTRY_VERIFY(f.workspace->releases().isEmpty());
	f.workspace->openDialog(u"update"_s);
	waitUpdateDialog(updateDialog);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!f.workspace->releasesIncludePrerelease());
	// 6) Checking from Settings with catalog response avoids list_releases when subsequently opening UpdateDialog.
	f.workspace->closeDialog();
	QTRY_COMPARE(findByName(window->contentItem(), u"updateDialog"_s), nullptr);
	QTRY_VERIFY(!f.workspace->releases().isEmpty());
	f.workspace->reloadConfig();
	QTRY_VERIFY(f.workspace->releases().isEmpty());
	f.stub.setUpdateStatus(stableStatus);
	f.stub.pushUpdateStatus(stableStatus);
	QTRY_COMPARE(f.workspace->updateStatus().value(u"currentVersion"_s).toString(), u"0.2.7"_s);
	f.stub.setCheckUpdateCatalog(QJsonObject{{u"releases"_s, stableCatalog},
	                                         {u"page"_s, 1},
	                                         {u"has_more"_s, false},
	                                         {u"include_prerelease"_s, false}});
	f.stub.clearUpdateRequests();
	f.workspace->checkForUpdates(true);
	QTRY_VERIFY(!f.workspace->updateChecking());
	QCOMPARE(countRequests(u"check_update"_s), 1);
	QCOMPARE(countRequests(u"list_releases"_s), 0);
	f.workspace->openDialog(u"update"_s);
	waitUpdateDialog(updateDialog);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!f.workspace->loadingReleaseDetail());
	QCOMPARE(countRequests(u"list_releases"_s), 0);
	QCOMPARE(countRequests(u"get_release_notes"_s), 1);
	f.stub.setCheckUpdateCatalog(std::nullopt);
	// Error check without catalog preserves cached catalog and clears resetSelectionPending once checking finishes.
	QJsonObject checkErrStatus = stableStatus;
	checkErrStatus[u"phase"_s] = u"error"_s;
	checkErrStatus[u"error"_s] = u"Temporary check error"_s;
	f.stub.setCheckUpdateStatus(checkErrStatus);
	f.stub.clearUpdateRequests();
	auto* checkBtnStep6 = findByName(updateDialog, u"updateCheckButton"_s);
	QVERIFY(checkBtnStep6 != nullptr);
	clickCenter(checkBtnStep6);
	QTRY_COMPARE(countRequests(u"check_update"_s), 1);
	QTRY_VERIFY(!f.workspace->updateChecking());
	QTRY_VERIFY(!updateDialog->property("resetSelectionPending").toBool());
	QCOMPARE(countRequests(u"list_releases"_s), 0);
	f.stub.setCheckUpdateStatus({});
	QVERIFY2(warningSpy.isEmpty(), "UpdateDialog catalog/on-demand/prerelease/pills test emitted QML warnings");
}

void TestMainWindow::sessionRowCloseButtonOnRow2KeepsRow1PinAndStatusStationary()
{
	MainFixture f;
	const QJsonArray doneTodos{QJsonObject{{u"content"_s, u"First"_s}, {u"status"_s, u"completed"_s}},
	                           QJsonObject{{u"content"_s, u"Second"_s}, {u"status"_s, u"completed"_s}}};
	QJsonObject sesA = sessionInfoJson(u"ses_a"_s, {.name = u"worker-alpha-long-peer-name"_s, .title = u"Pinned task"_s, .createdAt = 1, .pinnedAt = 1000});
	sesA.insert(u"todos"_s, doneTodos);
	QJsonObject sesB = sessionInfoJson(u"ses_b"_s, {.name = u"worker-beta"_s, .title = u"Unpinned task"_s, .createdAt = 2});
	sesB.insert(u"todos"_s, doneTodos);
	f.stub.setSession(u"ses_a"_s, sesA);
	f.stub.setSession(u"ses_b"_s, sesB);
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	// MainFixture already has two rows. Apply the pin before creating the ListView,
	// or its move transition can slide A out from under the stationary pointer.
	QTRY_COMPARE(f.workspace->sessions()->pinnedCount(), 1);
	QCOMPARE(f.workspace->sessions()->indexOf(u"ses_a"_s), 0);
	QVERIFY(f.workspace->sessions()->isPinnedAt(0));

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	auto* runningList = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"runningList"_s; });
	QVERIFY(runningList != nullptr);
	const auto findRow = [&](const QString& sessionId) -> QQuickItem* {
		return findItem(runningList, [&sessionId](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("SessionRow_QMLTYPE")
			       && item->property("sessionId").toString() == sessionId;
		});
	};
	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	QQuickItem* rowA = nullptr;
	QQuickItem* rowB = nullptr;
	QTRY_VERIFY([&] {
		rowA = findRow(u"ses_a"_s);
		rowB = findRow(u"ses_b"_s);
		return rowA != nullptr && rowB != nullptr;
	}());

	QTest::mouseMove(window, QPoint(window->width() - 20, window->height() - 20));
	QTRY_VERIFY(!rowA->property("hovered").toBool());
	QQuickItem* pinA = findByName(rowA, u"sessionRowPinButton"_s);
	QQuickItem* closeA = findByName(rowA, u"sessionRowCloseButton"_s);
	QQuickItem* statusA = findByName(rowA, u"sessionRowStatus"_s);
	QQuickItem* subtitleA = findByName(rowA, u"sessionRowSubtitle"_s);
	QVERIFY(pinA && closeA && statusA && subtitleA);
	QTRY_VERIFY(pinA->isVisible() && qFuzzyCompare(pinA->opacity(), 1.0));
	QCOMPARE(statusA->opacity(), 1.0);
	QVERIFY(qFuzzyCompare(closeA->opacity(), 0.0));
	const qreal pinAXBefore = pinA->mapToScene(QPointF(0, 0)).x();
	const qreal pinAYBefore = pinA->mapToScene(QPointF(0, 0)).y();
	const qreal statusAXBefore = statusA->mapToScene(QPointF(0, 0)).x();

	const QPoint rowACenter = rowA->mapToScene(QPointF(rowA->width() / 2.0, rowA->height() / 2.0)).toPoint();
	QTest::mouseMove(window, rowACenter);
	QTRY_VERIFY(rowA->property("hovered").toBool());
	QTRY_VERIFY(closeA->isVisible() && closeA->opacity() > 0.9);
	QVERIFY(closeA->mapToScene(QPointF(0, 0)).y() > pinAYBefore + 10.0);
	QVERIFY(qAbs(pinA->mapToScene(QPointF(0, 0)).x() - pinAXBefore) < 0.5);
	QCOMPARE(statusA->opacity(), 1.0);
	QVERIFY(qAbs(statusA->mapToScene(QPointF(0, 0)).x() - statusAXBefore) < 0.5);
	QVERIFY(subtitleA->mapToScene(QPointF(subtitleA->width(), 0)).x() <= closeA->mapToScene(QPointF(0, 0)).x());

	// Unpinned row also keeps status visible on hover and shows close button on row 2 below pin button.
	QQuickItem* pinB = findByName(rowB, u"sessionRowPinButton"_s);
	QQuickItem* closeB = findByName(rowB, u"sessionRowCloseButton"_s);
	QQuickItem* statusB = findByName(rowB, u"sessionRowStatus"_s);
	QVERIFY(pinB && closeB && statusB);
	const QPoint rowBCenter = rowB->mapToScene(QPointF(rowB->width() / 2.0, rowB->height() / 2.0)).toPoint();
	QTest::mouseMove(window, rowBCenter);
	QTRY_VERIFY(rowB->property("hovered").toBool());
	QTRY_VERIFY(pinB->isVisible() && pinB->opacity() > 0.9);
	QTRY_VERIFY(closeB->isVisible() && closeB->opacity() > 0.9);
	QCOMPARE(statusB->opacity(), 1.0);
	QVERIFY(closeB->mapToScene(QPointF(0, 0)).y() > pinB->mapToScene(QPointF(0, 0)).y() + 10.0);
	QVERIFY(qFuzzyCompare(pinA->width(), 20.0) && qFuzzyCompare(pinA->height(), 20.0));
	QVERIFY(qFuzzyCompare(closeA->width(), 20.0) && qFuzzyCompare(closeA->height(), 20.0));
	QVERIFY(closeA->mapToScene(QPointF(0, 0)).y() >= pinA->mapToScene(QPointF(0, pinA->height())).y() + 2.0);

	// Dynamic z-order raises hovered button's glow rim above its vertical neighbor.
	QQuickItem* tailA = pinA->parentItem();
	QVERIFY(tailA != nullptr);
	const QPoint pinACenter = pinA->mapToScene(QPointF(pinA->width() / 2.0, pinA->height() / 2.0)).toPoint();
	const QPoint closeACenter = closeA->mapToScene(QPointF(closeA->width() / 2.0, closeA->height() / 2.0)).toPoint();
	QTest::mouseMove(window, pinACenter);
	QTRY_VERIFY(pinA->property("hovered").toBool() && closeA->isVisible() && closeA->opacity() > 0.9);
	QVERIFY(tailA->z() > closeA->z());
	QTest::mouseMove(window, closeACenter);
	QTRY_VERIFY(closeA->property("hovered").toBool());
	QVERIFY(closeA->z() > tailA->z());
	// Clicking Unpin holds the row pinned during the 430ms pull-out animation before committing unpin.
	QTest::mouseMove(window, pinACenter);
	QTRY_VERIFY(pinA->property("hovered").toBool());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, pinACenter);
	QTRY_VERIFY(rowA->property("unpinPending").toBool());
	QVERIFY(rowA->property("pinned").toBool());
	QVERIFY(pinA->isVisible());
	QTRY_VERIFY([&] {
		QQuickItem* curA = findRow(u"ses_a"_s);
		return curA != nullptr && !curA->property("pinned").toBool();
	}());
	QQuickItem* settledA = findRow(u"ses_a"_s);
	QVERIFY(settledA != nullptr);
	QVERIFY(!settledA->property("unpinPending").toBool());
	QVERIFY(!settledA->property("unpinHold").toBool());
	QVERIFY2(warningSpy.isEmpty(), "SessionRow row-2 close button test emitted QML warnings");
}

void TestMainWindow::loadOlderKeepsTopMessageAnchoredAndDelegatesNonOverlapping()
{
	MainFixture f;
	f.workspace->settings()->setMessageWindowSize(10);

	constexpr int Total = 40;
	constexpr int InitialStartSeq = 20;
	QJsonArray allMessages;
	for(int i = 0; i < Total; ++i)
	{
		const bool isUser = (i % 2 == 0);
		QJsonObject msg{{u"id"_s, u"m_%1"_s.arg(i)},
		                {u"role"_s, isUser ? u"user"_s : u"assistant"_s},
		                {u"time"_s, 10 + i * 2},
		                {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s},
		                                                    {u"text"_s, u"Message %1 line 1\nLine 2\nLine 3\nLine 4"_s.arg(i)},
		                                                    {u"time"_s, 10 + i * 2}}}}};
		if(!isUser)
		{
			msg.insert(u"time_end"_s, 11 + i * 2);
		}
		allMessages.append(msg);
	}
	f.stub.setPagedMessages(u"ses_b"_s, allMessages, InitialStartSeq, QJsonArray{});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	window->resize(1000, 640);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	QQuickItem* chatView = nullptr;
	QTRY_VERIFY([&] {
		chatView = findByTypePrefix(window->contentItem(), "ChatView");
		return chatView != nullptr && chatView->property("sessionId").toString() == u"ses_b"_s
		       && chatView->property("count").toInt() == (Total - InitialStartSeq) * 2
		       && chatView->property("atYEnd").toBool()
		       && chatView->property("maxContentY").toReal() > chatView->property("minContentY").toReal() + 600.0;
	}());
	QCOMPARE(f.workspace->current()->loadedStart(), InitialStartSeq);
	QCOMPARE(f.workspace->current()->loadedEnd(), Total);
	QVERIFY(f.workspace->current()->hasMoreBefore());
	QVERIFY(!f.workspace->current()->hasNewer());

	const auto scrollToTop = [&] {
		chatView->setProperty("following", false);
		QVERIFY(QMetaObject::invokeMethod(chatView, "stopScrollMotion"));
		QVERIFY(QMetaObject::invokeMethod(chatView, "positionViewAtBeginning"));
		QVERIFY(QMetaObject::invokeMethod(chatView, "forceLayout"));
		QCoreApplication::processEvents();
		for(int attempt = 0; attempt < 4; ++attempt)
		{
			const qreal minY = chatView->property("minContentY").toReal();
			QVERIFY(QMetaObject::invokeMethod(chatView, "scrollTo", Q_ARG(QVariant, minY), Q_ARG(QVariant, false)));
			QCoreApplication::processEvents();
			if(std::abs(chatView->property("contentY").toReal() - chatView->property("minContentY").toReal()) <= 1.0)
			{
				break;
			}
		}
		QTRY_VERIFY(std::abs(chatView->property("contentY").toReal() - chatView->property("minContentY").toReal()) <= 1.0);
	};
	const auto assertDelegatesNonOverlapping = [&] {
		auto* contentItem = chatView->property("contentItem").value<QQuickItem*>();
		QVERIFY(contentItem != nullptr);
		auto* headerItem = chatView->property("headerItem").value<QQuickItem*>();
		auto* footerItem = chatView->property("footerItem").value<QQuickItem*>();
		const qreal contentY = chatView->property("contentY").toReal();
		const qreal viewBottom = contentY + chatView->height();
		QList<QQuickItem*> delegates;
		int visibleInViewport = 0;
		for(QQuickItem* child : contentItem->childItems())
		{
			if(child == nullptr || child == headerItem || child == footerItem || !child->isVisible() || child->height() <= 0.0)
			{
				continue;
			}
			delegates.append(child);
			if(child->y() + child->height() > contentY && child->y() < viewBottom)
			{
				++visibleInViewport;
			}
		}
		QVERIFY2(visibleInViewport >= 2, qPrintable(u"visibleInViewport=%1"_s.arg(visibleInViewport)));
		std::ranges::sort(delegates, [](const QQuickItem* a, const QQuickItem* b) {
			return a->y() != b->y() ? a->y() < b->y() : a->height() < b->height();
		});
		for(qsizetype i = 1; i < delegates.size(); ++i)
		{
			const QQuickItem* prev = delegates.at(i - 1);
			const QQuickItem* curr = delegates.at(i);
			QVERIFY2(prev->y() + prev->height() <= curr->y() + 0.5,
			         qPrintable(u"Overlapping delegates at %1: prev=[%2, %3) curr=[%4, %5)"_s
			                        .arg(i)
			                        .arg(prev->y())
			                        .arg(prev->y() + prev->height())
			                        .arg(curr->y())
			                        .arg(curr->y() + curr->height())));
		}
	};

	// 1) At top of [20, 40) (viewing seq 20), loadOlder prepends [10, 20) and evicts tail [30, 40).
	scrollToTop();
	if(QTest::currentTestFailed())
	{
		return;
	}
	QQuickItem* seq20Before = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(chatView, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, seq20Before), Q_ARG(int, 0));
		return seq20Before != nullptr;
	}());
	const qreal seq20ScreenYBefore = seq20Before->y() - chatView->property("contentY").toReal();

	f.workspace->current()->loadOlder();
	QTRY_COMPARE(f.workspace->current()->loadedStart(), 10);
	QTRY_COMPARE(f.workspace->current()->loadedEnd(), 30);
	QVERIFY(f.workspace->current()->hasMoreBefore());
	QVERIFY(f.workspace->current()->hasNewer());
	QTRY_VERIFY(!f.workspace->current()->isLoadingOlder());
	QTRY_VERIFY(!chatView->property("trimmingWindow").toBool());
	QTRY_VERIFY(!chatView->property("settlingPrepend").toBool());
	QVERIFY(!chatView->property("following").toBool());

	const qreal contentYAfterFirst = chatView->property("contentY").toReal();
	const qreal originYAfterFirst = chatView->property("originY").toReal();
	QVERIFY2(contentYAfterFirst > originYAfterFirst + 50.0,
	         qPrintable(u"Expected viewport anchored on seq 20: contentY=%1 originY=%2"_s.arg(contentYAfterFirst).arg(originYAfterFirst)));
	const int seq20RowAfter = f.workspace->current()->firstRowForSeq(20);
	QVERIFY(seq20RowAfter > 0);
	QQuickItem* seq20After = nullptr;
	QMetaObject::invokeMethod(chatView, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, seq20After), Q_ARG(int, seq20RowAfter));
	QVERIFY(seq20After != nullptr);
	const qreal seq20ScreenYAfter = seq20After->y() - contentYAfterFirst;
	QVERIFY2(std::abs(seq20ScreenYAfter - seq20ScreenYBefore) <= 2.0,
	         qPrintable(u"seq 20 shifted on screen: before=%1 after=%2"_s.arg(seq20ScreenYBefore).arg(seq20ScreenYAfter)));
	assertDelegatesNonOverlapping();
	if(QTest::currentTestFailed())
	{
		return;
	}

	// 2) Scroll to top of [10, 30) (viewing seq 10), loadOlder prepends [0, 10) and evicts tail [20, 30).
	scrollToTop();
	if(QTest::currentTestFailed())
	{
		return;
	}
	f.workspace->current()->loadOlder();
	QTRY_COMPARE(f.workspace->current()->loadedStart(), 0);
	QTRY_COMPARE(f.workspace->current()->loadedEnd(), 20);
	QVERIFY(!f.workspace->current()->hasMoreBefore());
	QVERIFY(f.workspace->current()->hasNewer());
	QTRY_VERIFY(!f.workspace->current()->isLoadingOlder());
	QTRY_VERIFY(!chatView->property("trimmingWindow").toBool());
	QTRY_VERIFY(!chatView->property("settlingPrepend").toBool());
	QVERIFY(!chatView->property("following").toBool());

	const qreal contentYAfterSecond = chatView->property("contentY").toReal();
	const qreal originYAfterSecond = chatView->property("originY").toReal();
	QVERIFY2(contentYAfterSecond > originYAfterSecond + 50.0,
	         qPrintable(u"Expected viewport anchored on seq 10: contentY=%1 originY=%2"_s.arg(contentYAfterSecond).arg(originYAfterSecond)));
	const int seq10RowAfter = f.workspace->current()->firstRowForSeq(10);
	QVERIFY(seq10RowAfter > 0);
	QQuickItem* seq10After = nullptr;
	QMetaObject::invokeMethod(chatView, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, seq10After), Q_ARG(int, seq10RowAfter));
	QVERIFY(seq10After != nullptr);
	const qreal seq10ScreenYAfter = seq10After->y() - contentYAfterSecond;
	QVERIFY2(seq10ScreenYAfter >= -1.0 && seq10ScreenYAfter < chatView->height() / 2.0,
	         qPrintable(u"seq 10 scrolled out of upper viewport: screenY=%1 viewHeight=%2"_s.arg(seq10ScreenYAfter).arg(chatView->height())));
	assertDelegatesNonOverlapping();
	QVERIFY2(warningSpy.isEmpty(), "loadOlder anchoring test emitted QML warnings");
}

void TestMainWindow::floatingWindowCloseBypassesBusyGuardWhenUpdateApplying()
{
	MainFixture f;
	f.workspace->setQuitOnUpdateApplying(false);
	f.stub.setSession(u"ses_a"_s, sessionInfoJson(u"ses_a"_s, {.title = u"Session ses_a"_s, .createdAt = 1, .state = u"running"_s, .attached = 1}));
	f.stub.broadcastSessions();
	QTRY_VERIFY(f.workspace->anySessionWorking());

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	QVERIFY(QTest::qWaitForWindowExposed(window));

	f.workspace->setFloatingMode(true);
	QTRY_VERIFY(f.workspace->isFloatingMode());
	QTRY_VERIFY(!window->isVisible());
	QQuickWindow* ballWin = nullptr;
	QTRY_VERIFY([&] {
		ballWin = window->findChild<QQuickWindow*>(u"floatingBallWindow"_s);
		return ballWin != nullptr && ballWin->isVisible();
	}());
	QVERIFY(QTest::qWaitForWindowExposed(ballWin));
	QQuickItem* floatingBall = findByTypePrefix(window->contentItem(), "FloatingBallWindow");
	QVERIFY(floatingBall != nullptr);
	QCOMPARE(floatingBall->property("confirmCloseShown").toBool(), false);

	// While a session is working, closing the floating window is rejected and reveals the confirm bar.
	QVERIFY(!ballWin->close());
	QVERIFY(ballWin->isVisible());
	QCOMPARE(floatingBall->property("confirmCloseShown").toBool(), true);

	// Pushing UpdateApplying bypasses the busy guard so the floating window closes silently.
	const QByteArray prevStateDir = qgetenv("REF_STATE_DIR");
	qputenv("REF_STATE_DIR", f.dir.path().toUtf8());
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
	f.stub.pushUpdateApplying(u"0.24.0"_s, u"0.25.0"_s, true);
	QTRY_VERIFY(f.workspace->isUpdateApplying());
	QVERIFY(ballWin->close());
	QTRY_VERIFY(!ballWin->isVisible());
	QVERIFY2(warningSpy.isEmpty(), "FloatingBallWindow update-applying close guard emitted QML warnings");
}

void TestMainWindow::splitUnfocusedPaneAllowsInteractiveControlsWithoutFocusing()
{
	MainFixture f;
	QJsonArray messages = manyMessagesJson();
	messages.append(QJsonObject{
		{u"id"_s, u"a_tail"_s},
		{u"role"_s, u"assistant"_s},
		{u"time"_s, 200},
		{u"time_end"_s, 205},
		{u"parts"_s, QJsonArray{
			QJsonObject{{u"type"_s, u"reasoning"_s}, {u"text"_s, u"Split reasoning"_s}, {u"time"_s, 200}, {u"time_end"_s, 201}},
			QJsonObject{{u"type"_s, u"tool"_s},
			            {u"call_id"_s, u"c_split_tool"_s},
			            {u"name"_s, u"bash"_s},
			            {u"purpose"_s, u"Check status"_s},
			            {u"state"_s, u"done"_s},
			            {u"input"_s, QJsonObject{{u"command"_s, u"echo ok"_s}}},
			            {u"output"_s, u"ok"_s},
			            {u"time"_s, 202},
			            {u"time_end"_s, 203}},
			QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Done"_s}, {u"time"_s, 204}},
		}},
	});
	f.stub.setMessages(u"ses_b"_s, messages);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid != nullptr);
	QQuickItem* tileB = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		for(QQuickItem* candidate : tiles)
		{
			if(candidate->property("sessionId").toString() == u"ses_b"_s && candidate->property("arrived").toBool())
			{
				tileB = candidate;
			}
		}
		return tileB != nullptr;
	}());
	f.workspace->focusTile({});
	QTRY_VERIFY(f.workspace->focusedTileId().isEmpty());

	QQuickItem* paneB = findByTypePrefix(tileB, "SessionPane");
	QQuickItem* chatB = findByTypePrefix(tileB, "ChatView");
	QQuickItem* statusLineB = paneB ? findByTypePrefix(paneB, "StatusLine") : nullptr;
	QQuickItem* posBtnB = statusLineB ? findByTypePrefix(statusLineB, "MessagePositionButton") : nullptr;
	QQuickItem* composerLoaderB = paneB ? findItem(paneB, [](QQuickItem* item) { return item->objectName() == u"composerLoader"_s; }) : nullptr;
	QVERIFY(paneB != nullptr && chatB != nullptr && statusLineB != nullptr && posBtnB != nullptr && composerLoaderB != nullptr);
	QTRY_VERIFY(!paneB->property("composerShown").toBool());
	QTRY_VERIFY(composerLoaderB->height() < 1.0);

	const auto waitComposerExpanded = [](QQuickItem* loader) {
		QTRY_VERIFY(loader->height() > 20.0);
		qreal prev = loader->height();
		QTRY_VERIFY([&] {
			QTest::qWait(30);
			const qreal now = loader->height();
			const bool stable = qAbs(now - prev) < 0.25 && now > 20.0;
			prev = now;
			return stable;
		}());
	};
	const auto waitScrollSettled = [](QQuickItem* chat) {
		QTRY_VERIFY(chat->property("following").toBool());
		QTRY_VERIFY(qAbs(chat->property("contentY").toReal() - chat->property("followTarget").toReal()) < 1.5);
	};
	waitScrollSettled(chatB);
	if(QTest::currentTestFailed())
	{
		return;
	}

	QQuickItem* toolBlock = nullptr;
	QQuickItem* reasoningBlock = nullptr;
	QQuickItem* scrollBar = nullptr;
	QTRY_VERIFY([&] {
		toolBlock = findItem(paneB, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ToolBlock_QMLTYPE")
			       && item->property("callId").toString() == u"c_split_tool"_s;
		});
		reasoningBlock = findByTypePrefix(paneB, "ReasoningBlock_QMLTYPE");
		scrollBar = findItem(chatB, [](QQuickItem* item) { return item->objectName() == u"chatScrollBar"_s; });
		return toolBlock != nullptr && toolBlock->isVisible()
		       && reasoningBlock != nullptr && reasoningBlock->isVisible()
		       && scrollBar != nullptr && scrollBar->property("scrollable").toBool()
		       && posBtnB->isVisible();
	}());
	QVERIFY(!toolBlock->property("expanded").toBool());
	QVERIFY(!reasoningBlock->property("expanded").toBool());

	// 1) Clicking a ToolBlock header in an unfocused tile expands & collapses it without focusing the tile.
	const QPoint toolHeaderPt = toolBlock->mapToScene(QPointF(toolBlock->width() / 2.0, 19.0)).toPoint();
	QTest::mouseMove(window, toolHeaderPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, toolHeaderPt, 20);
	QTRY_VERIFY(toolBlock->property("expanded").toBool());
	QTRY_VERIFY(!toolBlock->property("folding").toBool());
	waitScrollSettled(chatB);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	QVERIFY(!paneB->property("composerShown").toBool());

	const QPoint toolHeaderPt2 = toolBlock->mapToScene(QPointF(toolBlock->width() / 2.0, 19.0)).toPoint();
	QTest::mouseMove(window, toolHeaderPt2);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, toolHeaderPt2, 20);
	QTRY_VERIFY(!toolBlock->property("expanded").toBool());
	QTRY_VERIFY(!toolBlock->property("folding").toBool());
	waitScrollSettled(chatB);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	QVERIFY(!paneB->property("composerShown").toBool());

	// 2) Clicking a ReasoningBlock header in an unfocused tile expands it without focusing the tile.
	QQuickItem* reasoningHeader = findByTypePrefix(reasoningBlock, "QQuickRow");
	QVERIFY(reasoningHeader != nullptr);
	const QPoint reasoningHeaderPt = reasoningHeader->mapToScene(QPointF(reasoningHeader->width() / 2.0, reasoningHeader->height() / 2.0)).toPoint();
	QTest::mouseMove(window, reasoningHeaderPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, reasoningHeaderPt, 20);
	QTRY_VERIFY(reasoningBlock->property("expanded").toBool());
	QTRY_VERIFY(!reasoningBlock->property("folding").toBool());
	waitScrollSettled(chatB);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	QVERIFY(!paneB->property("composerShown").toBool());

	// 3) Clicking chatScrollBar and jumpToEnd in an unfocused tile scrolls without focusing the tile.
	const QPoint barTopPt = scrollBar->mapToScene(QPointF(scrollBar->width() / 2.0, 12.0)).toPoint();
	QTest::mouseMove(window, barTopPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, barTopPt, 20);
	QTRY_VERIFY(!chatB->property("following").toBool());
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	QVERIFY(!paneB->property("composerShown").toBool());

	QQuickItem* jumpBtn = nullptr;
	QTRY_VERIFY([&] {
		jumpBtn = findItem(paneB, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("CircleButton_QMLTYPE") && item->isVisible();
		});
		return jumpBtn != nullptr && jumpBtn->opacity() > 0.99;
	}());
	const QPoint jumpPt = jumpBtn->mapToScene(QPointF(jumpBtn->width() / 2.0, jumpBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(window, jumpPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, jumpPt, 20);
	waitScrollSettled(chatB);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!jumpBtn->isVisible());
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	QVERIFY(!paneB->property("composerShown").toBool());

	// 4) Clicking StatusLine interactive button keeps the tile unfocused; clicking StatusLine blank space focuses it.
	QObject* posPopupObj = nullptr;
	for(QObject* ch : posBtnB->children())
	{
		if(ch->objectName() == u"messagePositionPopup"_s)
		{
			posPopupObj = ch;
			break;
		}
	}
	QVERIFY(posPopupObj != nullptr);
	const QPoint posBtnPt = posBtnB->mapToScene(QPointF(posBtnB->width() / 2.0, posBtnB->height() / 2.0)).toPoint();
	QTest::mouseMove(window, posBtnPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, posBtnPt, 20);
	QTRY_VERIFY(posPopupObj->property("opened").toBool());
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	QVERIFY(!paneB->property("composerShown").toBool());
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!posPopupObj->property("opened").toBool());
	QVERIFY(f.workspace->focusedTileId().isEmpty());
	QVERIFY(!paneB->property("composerShown").toBool());

	QVERIFY(statusLineB->width() > 100.0);
	const QPoint statusBlankPt = statusLineB->mapToScene(QPointF(24.0, statusLineB->height() / 2.0)).toPoint();
	QTest::mouseMove(window, statusBlankPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, statusBlankPt, 20);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QTRY_VERIFY(paneB->property("composerShown").toBool());
	waitComposerExpanded(composerLoaderB);
	if(QTest::currentTestFailed())
	{
		return;
	}

	// 5) Unfocusing collapses the composer; clicking non-interactive chat blank space focuses and expands it again.
	f.workspace->focusTile({});
	QTRY_VERIFY(f.workspace->focusedTileId().isEmpty());
	QTRY_VERIFY(!paneB->property("composerShown").toBool());
	QTRY_VERIFY(composerLoaderB->height() < 1.0);
	waitScrollSettled(chatB);
	if(QTest::currentTestFailed())
	{
		return;
	}

	const QPoint blankPt = chatB->mapToScene(QPointF(8.0, chatB->height() / 2.0)).toPoint();
	QTest::mouseMove(window, blankPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, blankPt, 20);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QTRY_VERIFY(paneB->property("composerShown").toBool());
	waitComposerExpanded(composerLoaderB);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QVERIFY2(warningSpy.isEmpty(), "Split unfocused pane interaction test emitted QML warnings");
}

void TestMainWindow::splitQuestionCardKeyboardSubmissionAndFocusWork()
{
	MainFixture f;
	f.stub.add(u"ses_c"_s, 3);
	f.stub.setMessages(u"ses_c"_s, manyMessagesJson());
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->sessions()->count(), 3);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	window->resize(1200, 820);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->toggleSplit();
	QTRY_VERIFY(f.workspace->isSplitView());
	QQuickItem* tileGrid = findByTypePrefix(window->contentItem(), "TileGrid");
	QVERIFY(tileGrid != nullptr);
	QTRY_COMPARE(tileGrid->property("columns").toInt(), 2);
	QQuickItem* tileB = nullptr;
	QQuickItem* tileC = nullptr;
	QTRY_VERIFY([&] {
		QList<QQuickItem*> tiles;
		collectTiles(tileGrid, tiles);
		tileB = nullptr;
		tileC = nullptr;
		for(QQuickItem* candidate : tiles)
		{
			const QString id = candidate->property("sessionId").toString();
			if(id == u"ses_b"_s && candidate->property("arrived").toBool())
			{
				tileB = candidate;
			}
			else if(id == u"ses_c"_s && candidate->property("arrived").toBool())
			{
				tileC = candidate;
			}
		}
		return tileB != nullptr && tileC != nullptr && tileB->width() > 100.0 && tileC->width() > 100.0;
	}());

	QQuickItem* paneB = findByTypePrefix(tileB, "SessionPane");
	QQuickItem* paneC = findByTypePrefix(tileC, "SessionPane");
	QQuickItem* questionCardB = paneB ? findByTypePrefix(paneB, "QuestionCard") : nullptr;
	QQuickItem* choicesB = questionCardB ? findByTypePrefix(questionCardB, "QQuickFlickable") : nullptr;
	QQuickItem* permissionKeysB = paneB ? findItem(paneB, [](QQuickItem* item) { return item->objectName() == u"permissionKeys"_s; }) : nullptr;
	QQuickItem* composerLoaderB = paneB ? findItem(paneB, [](QQuickItem* item) { return item->objectName() == u"composerLoader"_s; }) : nullptr;
	QQuickItem* singlePane = findItem(window->contentItem(), [&](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("SessionPane") && item != paneB && item != paneC;
	});
	ChatSession* sessionA = f.workspace->session(u"ses_a"_s);
	ChatSession* sessionB = f.workspace->session(u"ses_b"_s);
	QVERIFY(paneB != nullptr && paneC != nullptr && questionCardB != nullptr && choicesB != nullptr && permissionKeysB != nullptr && composerLoaderB != nullptr);
	QVERIFY(singlePane != nullptr && sessionA != nullptr && sessionB != nullptr);
	QVERIFY(!singlePane->property("keysEnabled").toBool());

	const auto makeOption = [](const QString& label, const QString& desc, bool isDefault) {
		return QJsonObject{{u"label"_s, label}, {u"description"_s, desc}, {u"default"_s, isDefault}};
	};
	const auto makeQuestion = [](const QString& header, const QString& prompt, const QJsonArray& options, bool multiple, bool custom) {
		return QJsonObject{{u"header"_s, header}, {u"question"_s, prompt}, {u"options"_s, options}, {u"multiple"_s, multiple}, {u"custom"_s, custom}};
	};
	const auto makeRequest = [](const QString& sessionId, const QString& callId, const QJsonArray& questions) {
		return QJsonObject{{u"session_id"_s, sessionId},
		                   {u"message_id"_s, u"msg_q"_s},
		                   {u"call_id"_s, callId},
		                   {u"questions"_s, questions},
		                   {u"time"_s, 1}};
	};
	const auto findRowByLabel = [&](const QString& label) -> QQuickItem* {
		return findItem(questionCardB, [&label](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("QuestionRow")
			       && item->isVisible() && item->width() > 0.0 && item->height() > 0.0
			       && item->property("label").toString() == label;
		});
	};
	const auto findCustomRow = [&]() -> QQuickItem* {
		return findItem(questionCardB, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("QuestionRow")
			       && item->isVisible() && item->width() > 0.0 && item->height() > 0.0
			       && item->property("custom").toBool();
		});
	};

	// 1) Unfocused split tile with a multi-question card: clicking Q1 focuses the tile without
	// restarting the guard, keeps focus on permissionKeys, and Enter submits the form.
	f.workspace->focusTile({});
	QTRY_VERIFY(f.workspace->focusedTileId().isEmpty());
	QTRY_VERIFY(composerLoaderB->height() < 1.0);
	const QJsonArray multiQuestions{
		makeQuestion(u"Target"_s, u"Pick target?"_s, QJsonArray{makeOption(u"Alpha"_s, u"First"_s, true), makeOption(u"Beta"_s, u"Second"_s, false)}, false, false),
		makeQuestion(u"Mode"_s, u"Pick mode?"_s, QJsonArray{makeOption(u"Fast"_s, u"Quick"_s, true), makeOption(u"Safe"_s, u"Careful"_s, false)}, false, false),
	};
	f.stub.pushQuestion(u"ses_b"_s, makeRequest(u"ses_b"_s, u"call_split_multi"_s, multiQuestions));
	QTRY_VERIFY(sessionB->question()->isActive());
	QTRY_VERIFY(sessionB->answerKeysActive());
	QQuickItem* betaRow = nullptr;
	QPoint betaPt;
	QTRY_VERIFY([&] {
		betaRow = findRowByLabel(u"Beta"_s);
		if(betaRow == nullptr)
		{
			return false;
		}
		betaPt = betaRow->mapToScene(QPointF(betaRow->width() / 2.0, betaRow->height() / 2.0)).toPoint();
		return choicesB->contains(choicesB->mapFromScene(QPointF(betaPt)));
	}());
	QTest::mouseMove(window, betaPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, betaPt, 20);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QTRY_COMPARE(sessionB->question()->page(), 1);
	QVERIFY(sessionB->answerKeysActive());
	QTRY_VERIFY(permissionKeysB->hasActiveFocus());
	QCoreApplication::processEvents();
	QVERIFY(permissionKeysB->hasActiveFocus());

	QTest::keyClick(window, Qt::Key_Return);
	QTRY_VERIFY(sessionB->question()->isConfirming());
	QVERIFY(permissionKeysB->hasActiveFocus());
	QTest::keyClick(window, Qt::Key_Return);
	QTRY_COMPARE(f.stub.questionReplies().size(), 1);
	const QJsonObject multiReply = f.stub.questionReplies().first();
	QCOMPARE(multiReply.value(u"session_id"_s).toString(), u"ses_b"_s);
	QCOMPARE(multiReply.value(u"call_id"_s).toString(), u"call_split_multi"_s);
	QCOMPARE(multiReply.value(u"answers"_s).toArray(),
	         (QJsonArray{QJsonValue(QJsonArray{u"Beta"_s}), QJsonValue(QJsonArray{u"Fast"_s})}));
	f.stub.pushQuestionResolved(u"ses_b"_s, u"call_split_multi"_s);
	QTRY_VERIFY(!sessionB->question()->isActive());

	// 2) Unfocused split tile with a custom row: clicking the custom row focuses the tile, keeps
	// focus on QuestionRow's TextInput across Qt.callLater, then hands focus back to permissionKeys.
	f.stub.clearQuestionReplies();
	f.workspace->focusTile({});
	QTRY_VERIFY(f.workspace->focusedTileId().isEmpty());
	QTRY_VERIFY(composerLoaderB->height() < 1.0);
	const QJsonArray customQuestions{
		makeQuestion(u"Note"_s, u"Pick or type?"_s, QJsonArray{makeOption(u"Default"_s, QString(), true)}, false, true),
		makeQuestion(u"Next"_s, u"Proceed?"_s, QJsonArray{makeOption(u"Go"_s, QString(), true)}, false, false),
	};
	f.stub.pushQuestion(u"ses_b"_s, makeRequest(u"ses_b"_s, u"call_split_custom"_s, customQuestions));
	QTRY_VERIFY(sessionB->question()->isActive());
	QTRY_VERIFY(sessionB->answerKeysActive());
	QQuickItem* customRow = nullptr;
	QPoint customPt;
	QTRY_VERIFY([&] {
		customRow = findCustomRow();
		if(customRow == nullptr)
		{
			return false;
		}
		customPt = customRow->mapToScene(QPointF(customRow->width() / 2.0, customRow->height() / 2.0)).toPoint();
		return choicesB->contains(choicesB->mapFromScene(QPointF(customPt)));
	}());
	QTest::mouseMove(window, customPt);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, customPt, 20);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QTRY_VERIFY(sessionB->question()->isEditing());
	QPointer<QQuickItem> customInput;
	QTRY_VERIFY([&] {
		// Re-query the custom row because startCustom() emits changed() and Repeater recreates delegates.
		QQuickItem* activeCustomRow = findCustomRow();
		customInput = activeCustomRow ? findByTypePrefix(activeCustomRow, "QQuickTextInput") : nullptr;
		return customInput != nullptr && customInput->isVisible() && customInput->hasActiveFocus();
	}());
	QCoreApplication::processEvents();
	QTest::qWait(50);
	QVERIFY(sessionB->question()->isEditing());
	QVERIFY(customInput != nullptr);
	QVERIFY(customInput->hasActiveFocus());

	typeAsciiText(window, u"custom"_s);
	QVERIFY(customInput != nullptr);
	QCOMPARE(customInput->property("text").toString(), u"custom"_s);
	QTest::keyClick(window, Qt::Key_Return);
	QTRY_VERIFY(!sessionB->question()->isEditing());
	QTRY_COMPARE(sessionB->question()->page(), 1);
	QTRY_VERIFY(permissionKeysB->hasActiveFocus());

	QTest::keyClick(window, Qt::Key_Return);
	QTRY_VERIFY(sessionB->question()->isConfirming());
	QVERIFY(permissionKeysB->hasActiveFocus());
	QTest::keyClick(window, Qt::Key_Return);
	QTRY_COMPARE(f.stub.questionReplies().size(), 1);
	const QJsonObject customReply = f.stub.questionReplies().first();
	QCOMPARE(customReply.value(u"session_id"_s).toString(), u"ses_b"_s);
	QCOMPARE(customReply.value(u"call_id"_s).toString(), u"call_split_custom"_s);
	QCOMPARE(customReply.value(u"answers"_s).toArray(),
	         (QJsonArray{QJsonValue(QJsonArray{u"custom"_s}), QJsonValue(QJsonArray{u"Go"_s})}));
	f.stub.pushQuestionResolved(u"ses_b"_s, u"call_split_custom"_s);
	QTRY_VERIFY(!sessionB->question()->isActive());

	// 3) Focused split tile with a simple question: hidden single-view pane does not steal focus,
	// Alt+Arrow tile switching still works while permissionKeys holds focus, and Down + Enter submits.
	f.stub.clearQuestionReplies();
	QCOMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	const QJsonArray simpleQuestions{
		makeQuestion(u"Confirm"_s, u"Continue?"_s, QJsonArray{makeOption(u"Yes"_s, QString(), true), makeOption(u"No"_s, QString(), false)}, false, false),
	};
	f.stub.pushQuestion(u"ses_b"_s, makeRequest(u"ses_b"_s, u"call_split_simple"_s, simpleQuestions));
	QTRY_VERIFY(sessionB->question()->isActive());
	QTRY_VERIFY(sessionB->answerKeysActive());
	QTRY_VERIFY(permissionKeysB->hasActiveFocus());

	f.stub.pushQuestion(u"ses_a"_s, makeRequest(u"ses_a"_s, u"call_hidden_single"_s, simpleQuestions));
	QTRY_VERIFY(sessionA->question()->isActive());
	QTRY_VERIFY(sessionA->answerKeysActive());
	QCoreApplication::processEvents();
	QVERIFY(permissionKeysB->hasActiveFocus());
	f.stub.pushQuestionResolved(u"ses_a"_s, u"call_hidden_single"_s);
	QTRY_VERIFY(!sessionA->question()->isActive());

	const Qt::Key toOther = tileB->x() < tileC->x() ? Qt::Key_Right : Qt::Key_Left;
	const Qt::Key backToB = tileB->x() < tileC->x() ? Qt::Key_Left : Qt::Key_Right;
	QTest::keyClick(window, toOther, Qt::AltModifier);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_c"_s);
	QCOMPARE(f.stub.questionReplies().size(), 0);
	QTest::keyClick(window, backToB, Qt::AltModifier);
	QTRY_COMPARE(f.workspace->focusedTileId(), u"ses_b"_s);
	QTRY_VERIFY(sessionB->answerKeysActive());
	QTRY_VERIFY(permissionKeysB->hasActiveFocus());

	QTest::keyClick(window, Qt::Key_Down);
	QTRY_COMPARE(sessionB->question()->highlightedRow(), 1);
	QTest::keyClick(window, Qt::Key_Return);
	QTRY_COMPARE(f.stub.questionReplies().size(), 1);
	const QJsonObject simpleReply = f.stub.questionReplies().first();
	QCOMPARE(simpleReply.value(u"session_id"_s).toString(), u"ses_b"_s);
	QCOMPARE(simpleReply.value(u"call_id"_s).toString(), u"call_split_simple"_s);
	QCOMPARE(simpleReply.value(u"answers"_s).toArray(), (QJsonArray{QJsonValue(QJsonArray{u"No"_s})}));
	f.stub.pushQuestionResolved(u"ses_b"_s, u"call_split_simple"_s);
	QTRY_VERIFY(!sessionB->question()->isActive());
	QVERIFY2(warningSpy.isEmpty(), "Split question card keyboard interaction test emitted QML warnings");
}

struct TestMainWindow::SplitScroll
{
	MainFixture f;
	QQmlEngine engine;
	QSignalSpy warnings{&engine, &QQmlEngine::warnings};
	std::unique_ptr<QObject> created;
	QQuickWindow* window = nullptr;
	QQuickItem* grid = nullptr;
	QQuickItem* outer = nullptr;
	QQuickItem* tile = nullptr;
	QQuickItem* pane = nullptr;
	QQuickItem* dock = nullptr;
	QQuickItem* card = nullptr;
	QQuickItem* choices = nullptr;
	QQuickItem* status = nullptr;
	QQuickItem* composer = nullptr;
	QQuickItem* input = nullptr;
	QQuickItem* editor = nullptr;
	ChatSession* session = nullptr;
	QString id;

	void open(bool severalRows)
	{
		if(severalRows)
		{
			f.stub.add(u"ses_c"_s, 3);
			f.stub.add(u"ses_d"_s, 4);
			f.stub.setMessages(u"ses_c"_s, manyMessagesJson());
			f.stub.setMessages(u"ses_d"_s, manyMessagesJson());
			f.stub.broadcastSessions();
			QTRY_COMPARE(f.workspace->sessions()->count(), 4);
		}
		engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
		engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& key) {
			return ws ? ws->session(key) : nullptr;
		}));
		QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
		QVERIFY2(component.isReady(), qPrintable(component.errorString()));
		created.reset(component.create());
		window = qobject_cast<QQuickWindow*>(created.get());
		QVERIFY2(window, qPrintable(component.errorString()));
		window->resize(severalRows ? QSize(900, 460) : QSize(1800, 540));
		QVERIFY(QTest::qWaitForWindowExposed(window));
		window->requestActivate();
		QTRY_VERIFY(window->isActive());
		f.workspace->toggleSplit();
		grid = findByTypePrefix(window->contentItem(), "TileGrid");
		outer = findByTypePrefix(grid, "QQuickFlickable");
		QVERIFY(grid && outer);
		QTRY_COMPARE(grid->property("count").toInt(), severalRows ? 3 : 1);
		QTRY_VERIFY(tilesOnTheGrid(grid, grid));
		QList<QQuickItem*> tiles;
		collectTiles(grid, tiles);
		for(auto* candidate : tiles)
		{
			if(candidate->property("place").toInt() == (severalRows ? 1 : 0))
				tile = candidate;
		}
		QVERIFY(tile);
		QTRY_VERIFY(tile->property("arrived").toBool());
		id = tile->property("sessionId").toString();
		session = f.workspace->session(id);
		QVERIFY(session);
		f.workspace->focusTile(id);
		QTRY_COMPARE(f.workspace->focusedTileId(), id);
		pane = findByTypePrefix(tile, "SessionPane");
		dock = findItem(pane, [](QQuickItem* item) { return item->objectName() == u"sessionDock"_s; });
		card = findByTypePrefix(dock, "QuestionCard");
		choices = findItem(card, [](QQuickItem* item) { return item->objectName() == u"questionViewport"_s; });
		status = findByTypePrefix(dock, "StatusLine");
		composer = findByTypePrefix(dock, "Composer");
		input = findItem(composer, [](QQuickItem* item) { return item->objectName() == u"composerViewport"_s; });
		auto* overlay = findItem(input, [](QQuickItem* item) { return item->objectName() == u"composerTokenOverlay"_s; });
		QVERIFY(pane && dock && choices && status && input && overlay);
		editor = overlay->parentItem();
		QTRY_VERIFY(editor->hasActiveFocus());
		QTRY_COMPARE(composer->height(), composer->property("fixedBox").toReal() + input->height());
		if(severalRows)
		{
			QTRY_COMPARE(tile->height(), 300.0);
			outer->setProperty("contentY", tile->y() - (outer->height() - tile->height()) / 2);
			QTRY_VERIFY(inside(tile, outer));
		}
	}

	static QRectF rect(QQuickItem* item, QQuickItem* parent) { return item->mapRectToItem(parent, item->boundingRect()); }
	static bool inside(QQuickItem* item, QQuickItem* parent)
	{
		return item->isVisible() && item->height() > 0 && parent->boundingRect().adjusted(-0.5, -0.5, 0.5, 0.5).contains(rect(item, parent));
	}
	static QPoint center(QQuickItem* item) { return item->mapToScene(item->boundingRect().center()).toPoint(); }
	static qreal offset(QQuickItem* item) { return item->property("contentY").toReal(); }
	void click(QQuickItem* item) { QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, center(item)); }
	void wheel(QPoint point, int delta, Qt::ScrollPhase phase = Qt::NoScrollPhase)
	{
		const bool mouse = phase == Qt::NoScrollPhase;
		QWheelEvent event(point, window->mapToGlobal(point), mouse ? QPoint() : QPoint(0, delta), mouse ? QPoint(0, delta) : QPoint(),
		                  Qt::NoButton, Qt::NoModifier, phase, false);
		QCoreApplication::sendEvent(window, &event);
	}
	void pixels(QQuickItem* item, int delta)
	{
		const QPoint point = center(item);
		wheel(point, 0, Qt::ScrollBegin);
		wheel(point, delta, Qt::ScrollUpdate);
		wheel(point, delta / 2, Qt::ScrollMomentum);
		wheel(point, 0, Qt::ScrollEnd);
	}

	static QString body() { return u"First line\n"_s + u"中英文\n\nLong line "_s.repeated(16) + QString(300, u'x') + u"\nEnd marker"_s; }
	void ask(const QString& call, QJsonArray options = {}, bool multiple = false)
	{
		const QJsonObject question{{u"header"_s, u"图片编辑工具"_s}, {u"question"_s, body()}, {u"options"_s, options},
		                           {u"multiple"_s, multiple}, {u"custom"_s, true}};
		f.stub.pushQuestion(id, {{u"session_id"_s, id}, {u"message_id"_s, u"msg_q"_s}, {u"call_id"_s, call},
		                         {u"questions"_s, QJsonArray{question}}, {u"time"_s, 1}});
		QTRY_COMPARE(session->question()->callId(), call);
		QTRY_VERIFY(session->answerKeysActive());
		QTRY_VERIFY(choices->property("interactive").toBool());
	}
	void queue(int count)
	{
		QJsonArray messages;
		for(int i = 0; i < count; ++i)
		{
			const QJsonObject text{{u"type"_s, u"text"_s}, {u"text"_s, u"Queued %1"_s.arg(i)}, {u"time"_s, 100}};
			messages.append(QJsonObject{{u"id"_s, u"q_%1"_s.arg(i)}, {u"role"_s, u"user"_s}, {u"time"_s, 100},
			                            {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}}, {u"parts"_s, QJsonArray{text}}});
		}
		f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, id},
		             {u"event"_s, QJsonObject{{u"type"_s, u"queue"_s}, {u"messages"_s, messages}}}});
		QTRY_COMPARE(session->composer()->queueCount(), count);
		auto* strip = findByTypePrefix(composer, "QueueStrip");
		QVERIFY(strip);
		QTRY_COMPARE(strip->height(), strip->property("targetHeight").toReal());
	}
};

void TestMainWindow::splitLongQuestionScrollsInsideCard()
{
	SplitScroll s;
	s.open(false);
	QVERIFY(!QTest::currentTestFailed());
	s.window->resize(s.window->width() + 1548 - qRound(s.tile->width()), s.window->height() + 465 - qRound(s.tile->height()));
	QTRY_COMPARE(qRound(s.tile->width()), 1548);
	QTRY_COMPARE(qRound(s.tile->height()), 465);
	const QJsonArray options{QJsonObject{{u"label"_s, u"One"_s}, {u"description"_s, u"Help\n"_s.repeated(40)}, {u"default"_s, false}},
	                         QJsonObject{{u"label"_s, u"Two"_s}, {u"description"_s, u"Short"_s}, {u"default"_s, true}}};
	s.ask(u"multi"_s, options, true);
	auto* prompt = s.session->question();
	QCOMPARE(prompt->highlightedRow(), 1);
	QCOMPARE(s.offset(s.choices), 0.0);
	QVERIFY(s.choices->clip());
	auto* text = findItem(s.choices, [](QQuickItem* item) { return item->property("text").toString() == SplitScroll::body(); });
	auto* dismiss = findByTypePrefix(s.card, "DialogButton");
	QVERIFY(text && dismiss);
	QVERIFY(s.rect(text, s.choices).top() >= 0 && s.rect(text, s.choices).top() < s.choices->height());
	QVERIFY(s.rect(s.choices, s.pane).bottom() < s.rect(dismiss, s.pane).top());
	QVERIFY(s.rect(dismiss, s.pane).bottom() < s.rect(s.status, s.pane).top());
	QVERIFY(s.rect(s.status, s.pane).bottom() <= s.rect(s.input, s.pane).top());
	s.pixels(s.choices, -10000);
	QTRY_VERIFY(s.choices->property("atYEnd").toBool());
	auto* last = findItem(s.choices, [](QQuickItem* item) { return item->property("custom").toBool(); });
	QVERIFY(last && s.inside(last, s.choices));
	QTest::keyClick(s.window, Qt::Key_K);
	QTRY_COMPARE(prompt->highlightedRow(), 0);
	QTRY_VERIFY(s.rect(text, s.choices).bottom() < 0); // first option is taller than the viewport
	s.pixels(s.choices, 40);
	QTRY_VERIFY(s.rect(text, s.choices).bottom() > 0 && s.rect(text, s.choices).bottom() <= s.choices->height());
	QTest::keyClick(s.window, Qt::Key_Return);
	QTRY_COMPARE(prompt->answers().first().size(), 2);
	QTest::keyClick(s.window, Qt::Key_Right);
	QTRY_VERIFY(prompt->isConfirming());
	QTRY_COMPARE(s.offset(s.choices), 0.0);
	QTRY_VERIFY(findItem(s.choices, [](QQuickItem* item) { return item->property("text").toString() == u"One, Two"_s; }));
	auto* submit = findItem(s.card, [](QQuickItem* item) { return item->property("filled").toBool(); });
	QVERIFY(submit && submit != dismiss);
	// The submit button becomes visible before Row has laid out the two buttons.
	QTRY_VERIFY(s.inside(submit, s.card) && s.inside(submit, s.pane) && s.inside(dismiss, s.card)
	            && s.rect(dismiss, s.card).right() < s.rect(submit, s.card).left());
	QSignalSpy submitted(prompt, &refgui::session::QuestionPrompt::submitRequested);
	QSignalSpy dismissed(prompt, &refgui::session::QuestionPrompt::dismissRequested);
	s.click(submit);
	QCOMPARE(dismissed.size(), 0);
	QCOMPARE(submitted.size(), 1);
	QTRY_COMPARE(s.f.stub.questionReplies().size(), 1);
	QVERIFY(!submit->isEnabled());
	s.click(submit);
	QCOMPARE(submitted.size(), 1);
	QCOMPARE(dismissed.size(), 0);
	s.f.stub.pushQuestionResolved(s.id, u"multi"_s);
	QTRY_VERIFY(!prompt->isActive());
	QCOMPARE(s.f.stub.questionReplies().size(), 1);
	QCOMPARE(s.f.stub.questionReplies().first().value(u"answers"_s).toArray(), (QJsonArray{QJsonValue(QJsonArray{u"One"_s, u"Two"_s})}));

	// An open completion must not intercept the dismiss click or survive a collapsed box.
	QTRY_VERIFY(s.editor->hasActiveFocus());
	QTest::keyClick(s.window, Qt::Key_Slash);
	auto* popup = findByTypePrefix(s.composer, "CompletionPopup");
	QVERIFY(popup);
	QTRY_VERIFY(popup->isVisible() && popup->property("count").toInt() >= 8 && s.inside(popup, s.pane));
	s.f.workspace->focusTile({});
	QTRY_VERIFY(!popup->isVisible() && !popup->property("open").toBool());
	s.f.workspace->focusTile(s.id);
	QTRY_VERIFY(popup->isVisible() && popup->property("open").toBool());
	s.ask(u"interrupt"_s);
	QVERIFY(!popup->isVisible() && !popup->property("open").toBool());
	QVERIFY(s.inside(dismiss, s.pane));
	s.click(dismiss);
	QCOMPARE(dismissed.size(), 1);
	QTRY_COMPARE(s.f.stub.questionReplies().size(), 2);
	QCOMPARE(s.f.stub.questionReplies().last().value(u"call_id"_s).toString(), u"interrupt"_s);
	QVERIFY(s.f.stub.questionReplies().last().value(u"answers"_s).isNull());
	QCOMPARE(s.session->composer()->text(), u"/"_s);
	s.f.stub.pushQuestionResolved(s.id, u"interrupt"_s);
	QTRY_VERIFY(s.editor->hasActiveFocus() && popup->property("open").toBool());
	s.session->composer()->clearDraft();

	s.window->resize(800, 540);
	QTRY_VERIFY(s.card->width() < 600);
	s.ask(u"custom"_s);
	QCOMPARE(s.offset(s.choices), 0.0);
	QTest::keyClick(s.window, Qt::Key_Down); // the only row was already highlighted
	QTRY_VERIFY(s.choices->property("atYEnd").toBool());
	text = findItem(s.choices, [](QQuickItem* item) { return item->property("text").toString() == SplitScroll::body(); });
	QVERIFY(text && s.rect(text, s.choices).bottom() > 0 && s.rect(text, s.choices).bottom() <= s.choices->height());
	s.pixels(s.choices, 10000);
	QTRY_COMPARE(s.offset(s.choices), 0.0);
	QTest::keyClick(s.window, Qt::Key_Return);
	QTRY_VERIFY(prompt->isEditing());
	QTRY_VERIFY(s.window->activeFocusItem() && s.inside(s.window->activeFocusItem(), s.choices));
	typeAsciiText(s.window, u"answer"_s);
	QTest::keyClick(s.window, Qt::Key_Escape);
	QTRY_VERIFY(!prompt->isEditing());
	QTRY_VERIFY(s.window->activeFocusItem() && s.window->activeFocusItem()->objectName() == u"permissionKeys"_s);
	s.window->resize(1200, 850);
	QTRY_VERIFY(s.tile->height() > 700);
	s.click(dismiss);
	QTRY_COMPARE(s.f.stub.questionReplies().size(), 3);
	s.f.stub.pushQuestionResolved(s.id, u"custom"_s);
	QTRY_VERIFY(!prompt->isActive());

	s.ask(u"resize"_s, options);
	QTest::keyClick(s.window, Qt::Key_Down);
	QTest::keyClick(s.window, Qt::Key_Return);
	QTRY_VERIFY(prompt->isEditing());
	QPointer<QQuickItem> field = findItem(s.choices, [](QQuickItem* item) { return item->hasActiveFocus(); });
	QVERIFY(field);
	QTRY_VERIFY(s.inside(field, s.choices));
	const qreal oldHeight = s.choices->height();
	const qreal oldContent = s.choices->property("contentHeight").toReal();
	s.window->resize(800, s.window->height());
	QTRY_VERIFY(s.choices->property("contentHeight").toReal() > oldContent);
	QTRY_VERIFY(tilesOnTheGrid(s.grid, s.grid) && field && s.inside(field, s.choices));
	QCOMPARE(s.choices->height(), oldHeight);
	auto* second = findItem(s.choices, [](QQuickItem* item) { return item->property("label").toString() == u"Two"_s; });
	QVERIFY(second && s.inside(second, s.choices));
	QTest::mouseMove(s.window, s.center(second) - QPoint(10, 0));
	QTest::mouseMove(s.window, s.center(second));
	QTRY_COMPARE(prompt->highlightedRow(), 1);
	s.window->resize(800, 460);
	QTRY_VERIFY(s.choices->height() < oldHeight && tilesOnTheGrid(s.grid, s.grid));
	QTRY_VERIFY(field && field->hasActiveFocus() && s.inside(field, s.choices));
	s.pixels(s.choices, 10000);
	QTRY_COMPARE(s.offset(s.choices), 0.0);
	QTest::keyClick(s.window, Qt::Key_Escape);
	QTRY_VERIFY(!prompt->isEditing());

	s.queue(6);
	s.pane->setProperty("keysEnabled", false);
	s.pane->setProperty("readOnly", true);
	auto* loader = findItem(s.dock, [](QQuickItem* item) { return item->objectName() == u"readOnlyQueueLoader"_s; });
	QVERIFY(loader);
	QTRY_VERIFY(!findByTypePrefix(s.dock, "Composer") && loader->property("active").toBool());
	auto* readOnlyQueue = findByTypePrefix(loader, "QueueStrip");
	QVERIFY(readOnlyQueue && readOnlyQueue->property("readOnly").toBool());
	QTRY_VERIFY(s.inside(readOnlyQueue, s.pane) && s.inside(s.status, s.pane) && s.inside(s.card, s.pane));
	QVERIFY(!dismiss->isVisible());
	s.pixels(s.choices, -10000);
	QTRY_VERIFY(s.choices->property("atYEnd").toBool());
	last = findItem(s.choices, [](QQuickItem* item) { return item->property("custom").toBool(); });
	QVERIFY(last && s.inside(last, s.choices));
	s.click(last);
	QVERIFY(!prompt->isEditing());
	s.f.stub.pushQuestionResolved(s.id, u"resize"_s);
	QTRY_VERIFY(!prompt->isActive());
	QCOMPARE(s.f.stub.questionReplies().size(), 3);
	QVERIFY(s.warnings.isEmpty());
}

void TestMainWindow::splitComposerFitsRemainingHeight()
{
	SplitScroll s;
	s.open(true);
	QVERIFY(!QTest::currentTestFailed());
	auto* model = s.session->composer();
	auto* view = s.input->property("contentItem").value<QQuickItem*>();
	auto* box = s.input->parentItem();
	auto* send = findByTypePrefix(s.composer, "SendButton");
	auto* tags = findByTypePrefix(s.composer, "ComposerTags");
	QVERIFY(view && box && send && tags);
	const qreal shortHeight = view->height();
	const auto cursorVisible = [&] {
		const auto cursor = s.editor->mapRectToItem(view, s.editor->property("cursorRectangle").toRectF());
		return cursor.top() >= -1 && cursor.bottom() <= view->height() + 1;
	};
	const QString draft = s.body().repeated(3);
	model->restoreDraft(draft, {});
	QTRY_COMPARE(s.editor->property("text").toString(), draft);
	QTRY_VERIFY(view->height() > shortHeight && view->height() < 220);
	QTRY_VERIFY(view->property("contentHeight").toReal() > 220);
	QTRY_COMPARE(box->height(), box->property("fullHeight").toReal());
	QVERIFY(s.inside(s.status, s.pane) && s.inside(send, s.pane));
	s.editor->setProperty("cursorPosition", 0);
	QTRY_VERIFY(cursorVisible());
	s.editor->setProperty("cursorPosition", draft.size());
	QTRY_VERIFY(cursorVisible() && s.offset(view) > 0);

	s.window->resize(900, 2240);
	QTRY_COMPARE(view->height(), 220.0);
	s.f.workspace->settings()->setUiScale(1.25);
	s.window->resize(900, 580);
	QTRY_COMPARE(s.tile->height(), 300.0);
	QTRY_VERIFY(view->height() < 220 && cursorVisible());
	s.f.workspace->settings()->setUiScale(1.0);
	s.window->resize(900, 460);
	QTRY_VERIFY(tilesOnTheGrid(s.grid, s.grid));
	s.outer->setProperty("contentY", s.tile->y() - (s.outer->height() - s.tile->height()) / 2);
	s.f.workspace->focusTile({});
	QTRY_COMPARE(box->height(), 0.0);
	s.f.workspace->focusTile(s.id);
	QTRY_COMPARE(box->height(), box->property("fullHeight").toReal());
	QCOMPARE(model->text(), draft);
	QTRY_VERIFY(s.editor->hasActiveFocus());
	s.ask(u"fit"_s);
	QTRY_COMPARE(box->height(), box->property("fullHeight").toReal());
	QVERIFY(view->height() >= s.composer->property("lineHeight").toReal());
	QVERIFY(s.choices->height() > 0 && s.inside(s.card, s.pane));

	const QString path = s.f.dir.filePath(u"sample.png"_s);
	QImage image(16, 16, QImage::Format_RGBA8888);
	image.fill(Qt::red);
	QVERIFY(image.save(path, "PNG"));
	QCOMPARE(model->attachUrls({QUrl::fromLocalFile(path)}), 1);
	s.queue(6);
	QTRY_COMPARE(box->height(), box->property("fullHeight").toReal());
	QTRY_VERIFY(s.dock->property("scrollable").toBool());
	QCOMPARE(view->height(), s.composer->property("lineHeight").toReal());
	auto* strip = findByTypePrefix(s.composer, "AttachmentStrip");
	auto* queue = findByTypePrefix(s.composer, "QueueStrip");
	QVERIFY(strip && queue);
	QVERIFY(s.inside(s.card, s.pane) && s.inside(s.status, s.pane));
	QVERIFY(s.rect(queue, s.dock).bottom() <= s.rect(strip, s.dock).top());
	QVERIFY(s.rect(strip, s.dock).bottom() <= s.rect(s.input, s.dock).top());
	QVERIFY(s.rect(s.input, s.dock).bottom() <= s.rect(tags, s.dock).top());
	auto* remove = findItem(queue, [&](QQuickItem* item) {
		return item->property("text").toString() == u"Remove"_s && s.inside(item, queue) && s.inside(item, s.pane);
	});
	QVERIFY(remove);
	const QString expected = model->text().trimmed() + u"\n\nQueued 0"_s;
	auto& fake = s.f.fake;
	fake.onRequest = [original = fake.onRequest, &fake](const QJsonObject& req) {
		if(req.value(u"op"_s) == u"remove_queued"_s)
			fake.respond(req, {{u"removed"_s, true}, {u"text"_s, u"Queued 0"_s}, {u"images"_s, QJsonArray{}}});
		else
			original(req);
	};
	const auto request = [&](const QString& op) {
		for(const QJsonObject& req : fake.requests())
		{
			if(req.value(u"op"_s) == op && req.value(u"session_id"_s) == s.id)
				return req;
		}
		return QJsonObject{};
	};
	s.click(remove);
	QTRY_COMPARE(request(u"remove_queued"_s).value(u"message_id"_s).toString(), u"q_0"_s);
	QTRY_COMPARE(model->text(), expected);
	QTRY_COMPARE(s.editor->property("text").toString(), expected);
	QCOMPARE(model->attachments()->rowCount(), 1);
	s.pixels(s.status, -500);
	QTRY_VERIFY(s.dock->property("atYEnd").toBool());
	QVERIFY(s.inside(strip, s.pane) && s.inside(s.input, s.pane));
	QVERIFY(s.inside(tags, s.pane) && s.inside(send, s.pane));
	QVERIFY(model->text().contains(draft));
	s.click(send);
	QTRY_COMPARE(request(u"prompt"_s).value(u"text"_s).toString(), expected);
	const auto images = request(u"prompt"_s).value(u"images"_s).toArray();
	QCOMPARE(images.size(), 1);
	QVERIFY(!images.first().toObject().value(u"data"_s).toString().isEmpty());
	QTRY_VERIFY(model->text().isEmpty());
	s.f.stub.pushQuestionResolved(s.id, u"fit"_s);
	s.queue(0);
	QTRY_VERIFY(!s.dock->property("scrollable").toBool() && s.offset(s.dock) == 0);
	QTRY_VERIFY(s.editor->hasActiveFocus());
	typeAsciiText(s.window, u"hello"_s);
	QCOMPARE(model->text(), u"hello"_s);
	QTest::keyClick(s.window, Qt::Key_Backspace);
	QCOMPARE(model->text(), u"hell"_s);
	QTRY_COMPARE(s.editor->property("lineCount").toInt(), 1);
	QTRY_COMPARE(view->height(), std::ceil(s.editor->implicitHeight()));
	QTRY_VERIFY(view->property("contentHeight").toReal() <= view->height());
	QVERIFY(s.warnings.isEmpty());
}

void TestMainWindow::splitLocalScrollDoesNotMoveGrid()
{
	SplitScroll s;
	s.open(true);
	QVERIFY(!QTest::currentTestFailed());
	const qreal gridY = s.offset(s.outer);
	QVERIFY(gridY > 0 && gridY + s.outer->height() < s.outer->property("contentHeight").toReal());
	auto* chat = findByTypePrefix(s.pane, "ChatView");
	auto* other = findItem(s.grid, [&](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("Tile_QMLTYPE") && item != s.tile;
	});
	auto* otherChat = findByTypePrefix(other, "ChatView");
	QVERIFY(chat && otherChat);
	QTRY_VERIFY(otherChat->property("following").toBool() && chat->property("following").toBool());
	const qreal otherY = s.offset(otherChat);
	const auto checkGrid = [&] {
		QCOMPARE(s.offset(s.outer), gridY);
		QCOMPARE(s.offset(otherChat), otherY);
		QVERIFY(chat->property("following").toBool());
		QCOMPARE(s.f.workspace->focusedTileId(), s.id);
	};
	const auto checkWheel = [&](QQuickItem* view) {
		auto* scroller = findByTypePrefix(view, "SmoothScroller");
		QVERIFY(scroller);
		s.pixels(view, 10000);
		QTRY_VERIFY(view->property("atYBeginning").toBool());
		const qreal top = s.offset(view);
		s.wheel(s.center(view), 120);
		s.wheel(s.center(view), -120);
		const qreal pending = scroller->property("wheelRemaining").toReal();
		QTRY_VERIFY2(s.offset(view) > top && !scroller->property("wheeling").toBool(),
		             qPrintable(u"top=%1 initialDelta=%2 contentY=%3 wheeling=%4"_s.arg(top).arg(pending).arg(s.offset(view))
		                            .arg(scroller->property("wheeling").toString())));
		s.pixels(view, -10000);
		QTRY_VERIFY(view->property("atYEnd").toBool());
		const qreal end = s.offset(view);
		s.wheel(s.center(view), -120);
		s.wheel(s.center(view), 120);
		QTRY_VERIFY(s.offset(view) < end && !scroller->property("wheeling").toBool());
		s.pixels(view, 10000);
		QTRY_VERIFY(view->property("atYBeginning").toBool());
		checkGrid();
	};

	s.session->composer()->restoreDraft(s.body(), {});
	auto* view = s.input->property("contentItem").value<QQuickItem*>();
	QVERIFY(view);
	QTRY_VERIFY(s.inside(view, s.pane) && view->property("contentHeight").toReal() > view->height());
	checkWheel(view);
	QVERIFY(!QTest::currentTestFailed());
	const QPoint start = view->mapToScene(QPointF(8, 12)).toPoint();
	QTest::mousePress(s.window, Qt::LeftButton, Qt::NoModifier, start);
	QTest::mouseMove(s.window, start + QPoint(60, 0));
	QTest::mouseRelease(s.window, Qt::LeftButton, Qt::NoModifier, start + QPoint(60, 0));
	QVERIFY(!s.editor->property("selectedText").toString().isEmpty());
	checkGrid();

	constexpr int queued = 9;
	s.queue(queued);
	auto* strip = findByTypePrefix(s.composer, "QueueStrip");
	auto* queue = findByTypePrefix(strip, "QQuickListView");
	QVERIFY(queue);
	QTRY_VERIFY(s.inside(queue, s.pane) && !s.dock->property("scrollable").toBool());
	// QueueRow animates independently of the strip. An empty range is also atYBeginning.
	QTRY_COMPARE(queue->property("contentHeight").toReal(), queued * strip->property("queueRowHeight").toReal());
	QTRY_VERIFY(queue->property("interactive").toBool());
	checkWheel(queue);
	QVERIFY(!QTest::currentTestFailed());
	s.queue(0);
	s.session->composer()->clearDraft();
	s.ask(u"routing"_s);
	QTRY_VERIFY(!s.dock->property("scrollable").toBool() && s.choices->height() > 50);
	checkWheel(s.choices);
	QVERIFY(!QTest::currentTestFailed());
	const std::unique_ptr<QPointingDevice> screen(QTest::createTouchDevice());
	// Qt Quick coalesces touch updates until the next frame, even across timer ticks.
	const auto moveTouch = [&](QPoint point) {
		QTest::touchEvent(s.window, screen.get()).move(0, point, s.window);
		QSignalSpy frame(s.window, &QQuickWindow::afterAnimating);
		s.window->update();
		return frame.wait();
	};
	const auto swipe = [&](QPoint point, int direction) {
		QTest::touchEvent(s.window, screen.get()).press(0, point, s.window);
		for(int i = 0; i < 4; ++i)
		{
			point.ry() += direction * 18;
			QVERIFY(moveTouch(point));
		}
		QTest::touchEvent(s.window, screen.get()).release(0, point, s.window);
		QTRY_VERIFY2(!s.choices->property("moving").toBool() && !s.dock->property("moving").toBool() && !s.outer->property("moving").toBool(),
		             qPrintable(u"moving: choices=%1 dock=%2 grid=%3"_s.arg(s.choices->property("moving").toString(),
		                                                                      s.dock->property("moving").toString(),
		                                                                      s.outer->property("moving").toString())));
		checkGrid();
	};
	swipe(s.center(s.choices), 1); // past the beginning
	QVERIFY(!QTest::currentTestFailed());
	QCOMPARE(s.offset(s.choices), 0.0);
	swipe(s.center(s.choices), -1);
	QVERIFY(!QTest::currentTestFailed());
	QVERIFY(s.offset(s.choices) > 0);
	s.pixels(s.choices, -10000);
	QTRY_VERIFY(s.choices->property("atYEnd").toBool());
	swipe(s.center(s.choices), -1); // past the end
	QVERIFY(!QTest::currentTestFailed());
	QVERIFY(s.choices->property("atYEnd").toBool());
	swipe(s.center(s.choices), 1);
	QVERIFY(!QTest::currentTestFailed());
	QVERIFY(!s.choices->property("atYEnd").toBool());
	s.pixels(s.choices, 10000);
	auto* bar = findByTypePrefix(s.choices, "ThemedScrollBar");
	QVERIFY(bar);
	auto* handle = bar->property("contentItem").value<QQuickItem*>();
	QVERIFY(handle);
	const QPoint grab = s.center(handle);
	QTest::mousePress(s.window, Qt::LeftButton, Qt::NoModifier, grab);
	QTest::mouseMove(s.window, grab + QPoint(0, 24));
	QTest::mouseRelease(s.window, Qt::LeftButton, Qt::NoModifier, grab + QPoint(0, 24));
	QTRY_VERIFY(s.offset(s.choices) > 0);
	QVERIFY(!s.session->question()->isEditing());
	QVERIFY(s.window->activeFocusItem());
	QCOMPARE(s.window->activeFocusItem()->objectName(), u"permissionKeys"_s);
	checkGrid();

	const auto checkTouchBar = [&](QQuickItem* viewport, QQuickItem* scrollBar) {
		QVERIFY(scrollBar && scrollBar->property("interactive").toBool());
		auto* thumb = scrollBar->property("contentItem").value<QQuickItem*>();
		QVERIFY(thumb);
		const qreal end = viewport->property("contentHeight").toReal() - viewport->height();
		for(int direction : {1, -1})
		{
			viewport->setProperty("contentY", direction > 0 ? 0.0 : end);
			QTRY_VERIFY(viewport->property(direction > 0 ? "atYBeginning" : "atYEnd").toBool());
			QTRY_VERIFY(s.inside(thumb, s.pane));
			const qreal before = s.offset(viewport);
			QPoint point = s.center(thumb);
			QTest::touchEvent(s.window, screen.get()).press(0, point, s.window);
			const bool pressed = scrollBar->property("pressed").toBool();
			for(int i = 0; i < 3; ++i)
			{
				point.ry() += direction * 10;
				QVERIFY(moveTouch(point));
			}
			const bool held = scrollBar->property("pressed").toBool();
			const qreal dragged = s.offset(viewport) - before;
			QTest::touchEvent(s.window, screen.get()).release(0, point, s.window);
			QVERIFY(pressed && held);
			QTRY_VERIFY(!viewport->property("moving").toBool() && !s.outer->property("moving").toBool());
			QVERIFY(direction * (s.offset(viewport) - before) > 0);
			QTRY_VERIFY(!scrollBar->property("pressed").toBool());
			QVERIFY(direction * dragged > 0);
			QVERIFY(!s.session->question()->isEditing() && s.f.stub.questionReplies().isEmpty());
			QVERIFY(s.window->activeFocusItem());
			QCOMPARE(s.window->activeFocusItem()->objectName(), u"permissionKeys"_s);
			checkGrid();
		}
	};
	checkTouchBar(s.choices, bar);
	QVERIFY(!QTest::currentTestFailed());

	s.pixels(s.choices, -10000);
	s.queue(8);
	QTRY_VERIFY(s.dock->property("scrollable").toBool());
	QTRY_COMPARE(s.card->height(), s.card->property("minimumHeight").toReal());
	s.pixels(s.choices, -10000);
	QTRY_VERIFY(s.choices->property("atYEnd").toBool());
	QTRY_VERIFY(s.offset(s.dock) > 0);
	QTRY_VERIFY(s.dock->property("atYEnd").toBool());
	const QPoint dockEdge = s.dock->mapToScene(QPointF(8, s.dock->height() / 2)).toPoint();
	swipe(dockEdge, -1);
	QVERIFY(!QTest::currentTestFailed());
	QVERIFY(s.dock->property("atYEnd").toBool());
	swipe(dockEdge, 1);
	QVERIFY(!QTest::currentTestFailed());
	QVERIFY(!s.dock->property("atYEnd").toBool());
	auto* dockBar = findItem(s.dock, [](QQuickItem* item) { return item->objectName() == u"dockScrollBar"_s; });
	checkTouchBar(s.dock, dockBar);
	QVERIFY(!QTest::currentTestFailed());
	s.dock->setProperty("contentY", s.dock->property("contentHeight").toReal() - s.dock->height());
	QTRY_VERIFY(s.dock->property("atYEnd").toBool());
	s.session->composer()->restoreDraft(s.body(), {});
	QTRY_VERIFY(view->property("contentHeight").toReal() > view->height());
	s.pixels(view, -1000);
	QTRY_VERIFY(view->property("atYEnd").toBool());
	const qreal bottom = s.offset(s.dock);
	s.dock->setProperty("contentY", bottom - 24);
	QVERIFY(s.inside(view, s.pane));
	s.pixels(view, -20);
	QTRY_COMPARE(s.offset(s.dock), bottom);
	s.session->composer()->clearDraft();
	checkGrid();
	s.f.stub.pushQuestionResolved(s.id, u"routing"_s);
	s.queue(0);
	QTRY_VERIFY(!s.dock->property("scrollable").toBool() && s.inside(s.input, s.pane));
	s.pixels(s.input, -40);
	QTRY_VERIFY(s.offset(s.outer) > gridY);
	const QPoint padding = s.outer->mapToScene(QPointF(6, s.outer->height() / 2)).toPoint();
	s.wheel(padding, 120);
	QTRY_VERIFY(s.offset(s.outer) < gridY);
	QVERIFY(s.warnings.isEmpty());
}

void TestMainWindow::floatingInactiveOrDismissedAllowsPaneInteractionWithoutSummoningComposer()
{
	MainFixture f;
	QJsonArray messages = manyMessagesJson();
	messages.append(QJsonObject{
		{u"id"_s, u"a_tail"_s},
		{u"role"_s, u"assistant"_s},
		{u"time"_s, 200},
		{u"time_end"_s, 205},
		{u"parts"_s, QJsonArray{
			QJsonObject{{u"type"_s, u"tool"_s},
			            {u"call_id"_s, u"c_float_tool"_s},
			            {u"name"_s, u"bash"_s},
			            {u"purpose"_s, u"Check status"_s},
			            {u"state"_s, u"done"_s},
			            {u"input"_s, QJsonObject{{u"command"_s, u"echo ok"_s}}},
			            {u"output"_s, u"ok"_s},
			            {u"time"_s, 202},
			            {u"time_end"_s, 203}},
			QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Done"_s}, {u"time"_s, 204}},
		}},
	});
	f.stub.setMessages(u"ses_b"_s, messages);
	f.workspace->openSession(u"ses_b"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->sessionId() == u"ses_b"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->setFloatingMode(true);
	QTRY_VERIFY(f.workspace->isFloatingMode());
	QQuickWindow* ballWin = nullptr;
	QQuickItem* panelRoot = nullptr;
	QTRY_VERIFY([&] {
		ballWin = window->findChild<QQuickWindow*>(u"floatingBallWindow"_s);
		panelRoot = ballWin ? findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingPanelRoot"_s; }) : nullptr;
		return ballWin != nullptr && ballWin->isVisible() && panelRoot != nullptr;
	}());
	QQuickItem* floatingBall = findByTypePrefix(window->contentItem(), "FloatingBallWindow");
	QVERIFY(floatingBall != nullptr);
	QVERIFY(QTest::qWaitForWindowExposed(ballWin));
	ballWin->requestActivate();
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, QPoint(28, 28), 20);
	QTRY_VERIFY(ballWin->width() == 380 && ballWin->height() == 520 && panelRoot->isVisible());
	ballWin->requestActivate();
	QTRY_VERIFY(ballWin->isActive());
	QTRY_VERIFY(qAbs(panelRoot->scale() - 1.0) < 0.001 && panelRoot->opacity() > 0.999);

	QQuickItem* pane = nullptr;
	QQuickItem* chatView = nullptr;
	QQuickItem* statusLine = nullptr;
	QQuickItem* composerLoader = nullptr;
	QQuickItem* scrollBar = nullptr;
	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		pane = findByTypePrefix(ballWin->contentItem(), "SessionPane");
		chatView = pane ? findByTypePrefix(pane, "ChatView") : nullptr;
		statusLine = pane ? findByTypePrefix(pane, "StatusLine") : nullptr;
		composerLoader = pane ? findItem(pane, [](QQuickItem* item) { return item->objectName() == u"composerLoader"_s; }) : nullptr;
		scrollBar = chatView ? findItem(chatView, [](QQuickItem* item) { return item->objectName() == u"chatScrollBar"_s; }) : nullptr;
		toolBlock = pane ? findItem(pane, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ToolBlock_QMLTYPE")
			       && item->property("callId").toString() == u"c_float_tool"_s;
		}) : nullptr;
		return pane != nullptr && chatView != nullptr && statusLine != nullptr && composerLoader != nullptr
		       && scrollBar != nullptr && scrollBar->property("scrollable").toBool()
		       && toolBlock != nullptr && toolBlock->isVisible()
		       && pane->property("composerShown").toBool();
	}());
	const auto waitComposerExpanded = [](QQuickItem* loader) {
		QTRY_VERIFY(loader->height() > 20.0);
		qreal prev = loader->height();
		QTRY_VERIFY([&] {
			QTest::qWait(30);
			const qreal now = loader->height();
			const bool stable = qAbs(now - prev) < 0.25 && now > 20.0;
			prev = now;
			return stable;
		}());
	};
	const auto waitScrollSettled = [](QQuickItem* chat) {
		QTRY_VERIFY(chat->property("following").toBool());
		QTRY_VERIFY(qAbs(chat->property("contentY").toReal() - chat->property("followTarget").toReal()) < 1.5);
	};
	waitComposerExpanded(composerLoader);
	waitScrollSettled(chatView);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QVERIFY(!floatingBall->property("composerDismissed").toBool());
	QVERIFY(!toolBlock->property("expanded").toBool());

	// 1) Deactivating the expanded floating window sets composerDismissed = true so reactivating via controls won't pop the composer.
	QQuickWindow otherWin;
	otherWin.resize(120, 120);
	otherWin.show();
	QVERIFY(QTest::qWaitForWindowExposed(&otherWin));
	otherWin.requestActivate();
	QTRY_VERIFY(!ballWin->isActive());
	QTRY_VERIFY(floatingBall->property("composerDismissed").toBool());
	QTRY_VERIFY(!pane->property("composerShown").toBool());
	QTRY_VERIFY(composerLoader->height() < 1.0);
	otherWin.close();

	ballWin->requestActivate();
	QTRY_VERIFY(ballWin->isActive());
	QCoreApplication::processEvents();
	QVERIFY(floatingBall->property("composerDismissed").toBool());
	QVERIFY(!pane->property("composerShown").toBool());
	QTRY_VERIFY(composerLoader->height() < 1.0);
	waitScrollSettled(chatView);
	if(QTest::currentTestFailed())
	{
		return;
	}

	// 2) Clicking ToolBlock header, chatScrollBar, and jumpToEnd while composerDismissed keeps composerDismissed = true.
	const QPoint toolHeaderPt = toolBlock->mapToScene(QPointF(toolBlock->width() / 2.0, 19.0)).toPoint();
	QTest::mouseMove(ballWin, toolHeaderPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, toolHeaderPt, 20);
	QTRY_VERIFY(toolBlock->property("expanded").toBool());
	QTRY_VERIFY(!toolBlock->property("folding").toBool());
	waitScrollSettled(chatView);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QVERIFY(floatingBall->property("composerDismissed").toBool());
	QVERIFY(!pane->property("composerShown").toBool());

	const QPoint barTopPt = scrollBar->mapToScene(QPointF(scrollBar->width() / 2.0, 12.0)).toPoint();
	QTest::mouseMove(ballWin, barTopPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, barTopPt, 20);
	QTRY_VERIFY(!chatView->property("following").toBool());
	QVERIFY(floatingBall->property("composerDismissed").toBool());
	QVERIFY(!pane->property("composerShown").toBool());

	QQuickItem* jumpBtn = nullptr;
	QTRY_VERIFY([&] {
		jumpBtn = findItem(pane, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("CircleButton_QMLTYPE") && item->isVisible();
		});
		return jumpBtn != nullptr && jumpBtn->opacity() > 0.99;
	}());
	const QPoint jumpPt = jumpBtn->mapToScene(QPointF(jumpBtn->width() / 2.0, jumpBtn->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, jumpPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, jumpPt, 20);
	waitScrollSettled(chatView);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QTRY_VERIFY(!jumpBtn->isVisible());
	QVERIFY(floatingBall->property("composerDismissed").toBool());
	QVERIFY(!pane->property("composerShown").toBool());

	// 3) Clicking StatusLine blank summons the composer back; clicking ToolBlock header with composer open keeps it open.
	QVERIFY(statusLine->width() > 100.0);
	const QPoint statusBlankPt = statusLine->mapToScene(QPointF(24.0, statusLine->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, statusBlankPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, statusBlankPt, 20);
	QTRY_VERIFY(!floatingBall->property("composerDismissed").toBool());
	QTRY_VERIFY(pane->property("composerShown").toBool());
	waitComposerExpanded(composerLoader);
	waitScrollSettled(chatView);
	if(QTest::currentTestFailed())
	{
		return;
	}

	toolBlock = nullptr;
	QTRY_VERIFY([&] {
		toolBlock = findItem(pane, [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ToolBlock_QMLTYPE")
			       && item->property("callId").toString() == u"c_float_tool"_s;
		});
		return toolBlock != nullptr && toolBlock->isVisible() && toolBlock->property("expanded").toBool();
	}());
	const QPoint toolHeaderPt2 = toolBlock->mapToScene(QPointF(toolBlock->width() / 2.0, 19.0)).toPoint();
	QTest::mouseMove(ballWin, toolHeaderPt2);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, toolHeaderPt2, 20);
	QTRY_VERIFY(!toolBlock->property("expanded").toBool());
	QTRY_VERIFY(!toolBlock->property("folding").toBool());
	QVERIFY(!floatingBall->property("composerDismissed").toBool());
	QVERIFY(pane->property("composerShown").toBool());
	QVERIFY2(warningSpy.isEmpty(), "Floating inactive/dismissed pane interaction test emitted QML warnings");
}

void TestMainWindow::floatingPanelSessionsAndDialogsWorkWithoutWarnings()
{
	MainFixture f;
	f.stub.setModels(QJsonArray{
		QJsonObject{{u"provider"_s, u"p"_s}, {u"provider_name"_s, u"Provider"_s}, {u"id"_s, u"m1"_s}, {u"name"_s, u"Model One"_s}, {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}},
		QJsonObject{{u"provider"_s, u"p"_s}, {u"provider_name"_s, u"Provider"_s}, {u"id"_s, u"m2"_s}, {u"name"_s, u"Model Two"_s}, {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}},
	});
	const QJsonObject sesA = sessionInfoJson(u"ses_a"_s,
	                                         {.title = u"Session ses_a"_s,
	                                          .agent = u"build"_s,
	                                          .model = QJsonObject{{u"provider"_s, u"p"_s}, {u"model"_s, u"m1"_s}, {u"variant"_s, u"low"_s}},
	                                          .createdAt = 1,
	                                          .attached = 1});
	const QJsonObject sesB = sessionInfoJson(u"ses_b"_s, {.title = u"Working session"_s, .createdAt = 2, .state = u"running"_s});
	const QJsonObject sesIdle = sessionInfoJson(u"ses_idle"_s, {.title = u"Idle session"_s, .createdAt = 3});
	f.stub.setSession(u"ses_a"_s, sesA);
	f.stub.setSession(u"ses_b"_s, sesB);
	f.stub.setSession(u"ses_idle"_s, sesIdle);
	f.stub.addHistory(u"hist_old"_s, sessionInfoJson(u"hist_old"_s, {.title = u"Earlier chat"_s, .cwd = u"/work"_s, .createdAt = 10, .live = false}));
	f.stub.addHistory(u"hist_other"_s, sessionInfoJson(u"hist_other"_s, {.title = u"Other repo task"_s, .cwd = u"/other"_s, .createdAt = 11, .live = false}));
	f.stub.setMessages(u"hist_old"_s, QJsonArray{QJsonObject{{u"id"_s, u"m_hist_1"_s},
	                                                         {u"role"_s, u"assistant"_s},
	                                                         {u"time"_s, 10},
	                                                         {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Resumed from history"_s}, {u"time"_s, 10}}}}}});
	f.stub.broadcastSessions();
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_a"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, sesA}}}});
	f.workspace->reloadConfig();
	f.workspace->refreshHistory();
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 3);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 2);
	QTRY_COMPARE(f.workspace->config()->models().size(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window != nullptr);
	const auto flushBeforeEngineTeardown = qScopeGuard([&] {
		created.reset();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		engine.clearSingletons();
		engine.clearComponentCache();
		engine.collectGarbage();
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	});
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	f.workspace->setFloatingMode(true);
	QTRY_VERIFY(f.workspace->isFloatingMode());
	QQuickWindow* ballWin = nullptr;
	QQuickItem* panelRoot = nullptr;
	QTRY_VERIFY([&] {
		ballWin = window->findChild<QQuickWindow*>(u"floatingBallWindow"_s);
		panelRoot = ballWin ? findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingPanelRoot"_s; }) : nullptr;
		return ballWin != nullptr && ballWin->isVisible() && panelRoot != nullptr;
	}());
	QVERIFY(QTest::qWaitForWindowExposed(ballWin));
	ballWin->requestActivate();
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, QPoint(28, 28), 20);
	QTRY_VERIFY(ballWin->width() == 380 && ballWin->height() == 520 && panelRoot->isVisible());
	ballWin->requestActivate();
	QTRY_VERIFY(ballWin->isActive());
	QTRY_VERIFY(qAbs(panelRoot->scale() - 1.0) < 0.001 && panelRoot->opacity() > 0.999);

	QQuickItem* mainDialogHost = findByTypePrefix(window->contentItem(), "DialogHost_QMLTYPE");
	QQuickItem* floatingDialogHost = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingDialogHost"_s; });
	QVERIFY(mainDialogHost != nullptr && floatingDialogHost != nullptr);
	QVERIFY(!mainDialogHost->property("active").toBool());
	QVERIFY(floatingDialogHost->property("active").toBool());

	const auto clickCenter = [&](QQuickItem* item) {
		const QPoint pt = item->mapToScene(QPointF(item->width() / 2.0, item->height() / 2.0)).toPoint();
		QTest::mouseMove(ballWin, pt);
		QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, pt, 20);
	};

	// 1) Detaching reveals both Running and History lists with search input and filter menu.
	f.workspace->detachCurrent();
	QTRY_VERIFY(f.workspace->current() == nullptr);
	QQuickItem* sessionList = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingSessionList"_s; });
	QQuickItem* historyList = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingHistoryList"_s; });
	QQuickItem* searchInput = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingHistorySearchInput"_s; });
	QQuickItem* filterBtn = findItem(ballWin->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingHistoryFilterButton"_s; });
	QVERIFY(sessionList && historyList && searchInput && filterBtn);
	QTRY_VERIFY(sessionList->isVisible() && historyList->isVisible() && searchInput->isVisible() && filterBtn->isVisible());
	QCOMPARE(sessionList->property("count").toInt(), 3);
	QCOMPARE(historyList->property("count").toInt(), 2);

	// Filter menu toggles Only current directory.
	clickCenter(filterBtn);
	QObject* filterMenu = filterBtn->findChild<QObject*>(u"floatingHistoryFilterMenu"_s);
	QVERIFY(filterMenu != nullptr);
	QTRY_VERIFY(filterMenu->property("opened").toBool());
	QQuickItem* filterMenuContent = filterMenu->property("contentItem").value<QQuickItem*>();
	QVERIFY(filterMenuContent != nullptr);
	QQuickItem* currentDirItem = findItem(filterMenuContent, [](QQuickItem* item) { return item->objectName() == u"floatingHistoryFilterCurrentDir"_s; });
	QVERIFY(currentDirItem != nullptr);
	clickCenter(currentDirItem);
	QTRY_VERIFY(!filterMenu->property("opened").toBool());
	QTRY_VERIFY(!filterMenu->property("visible").toBool());
	QTRY_VERIFY(f.workspace->historyCurrentDir());
	QTRY_COMPARE(f.workspace->history()->rowCount(), 1);
	f.workspace->setHistoryFilter(u"all"_s, false);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 2);

	// Search input filters history and stays synced with Workspace.historySearch.
	clickCenter(searchInput);
	QTRY_VERIFY(searchInput->hasActiveFocus());
	typeAsciiText(ballWin, u"earlier"_s);
	QTRY_COMPARE(f.workspace->historySearch(), u"earlier"_s);
	QTRY_COMPARE(f.workspace->history()->rowCount(), 1);
	f.workspace->setHistorySearch(QString());
	QTRY_COMPARE(searchInput->property("text").toString(), QString());
	QTRY_COMPARE(f.workspace->history()->rowCount(), 2);

	// 2) Running rows allow closing: idle row closes directly; working row opens CloseDialog inside floatingDialogHost.
	const auto findRunningRow = [&](const QString& sessionId) -> QQuickItem* {
		return findItem(sessionList, [&sessionId](QQuickItem* item) {
			return item->objectName() == u"floatingSessionRow"_s
			       && item->isVisible()
			       && item->property("sessionId").toString() == sessionId;
		});
	};
	QQuickItem* idleRow = nullptr;
	QQuickItem* workingRow = nullptr;
	QTRY_VERIFY([&] {
		idleRow = findRunningRow(u"ses_idle"_s);
		workingRow = findRunningRow(u"ses_b"_s);
		return idleRow != nullptr && workingRow != nullptr;
	}());
	QVERIFY(idleRow->property("allowClose").toBool());
	QVERIFY(workingRow->property("allowClose").toBool());

	QQuickItem* idleCloseBtn = findItem(idleRow, [](QQuickItem* item) { return item->objectName() == u"sessionRowCloseButton"_s; });
	QVERIFY(idleCloseBtn != nullptr);
	const QPoint idleRowCenter = idleRow->mapToScene(QPointF(idleRow->width() / 2.0, idleRow->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, idleRowCenter);
	QTRY_VERIFY(idleCloseBtn->isVisible() && idleCloseBtn->opacity() > 0.9);
	clickCenter(idleCloseBtn);
	QTRY_COMPARE(f.workspace->sessions()->rowCount(), 2);
	QVERIFY(f.workspace->dialog().isEmpty());
	QTRY_VERIFY(workingRow != nullptr && qAbs(workingRow->y()) < 0.5);

	QQuickItem* workingCloseBtn = findItem(workingRow, [](QQuickItem* item) { return item->objectName() == u"sessionRowCloseButton"_s; });
	QVERIFY(workingCloseBtn != nullptr);
	const QPoint workingRowCenter = workingRow->mapToScene(QPointF(workingRow->width() / 2.0, workingRow->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, workingRowCenter);
	QTRY_VERIFY(workingCloseBtn->isVisible() && workingCloseBtn->opacity() > 0.9);
	clickCenter(workingCloseBtn);
	QTRY_COMPARE(f.workspace->dialog(), u"close"_s);
	QQuickItem* closeDialog = nullptr;
	QTRY_VERIFY([&] {
		closeDialog = findByTypePrefix(floatingDialogHost, "CloseDialog_QMLTYPE");
		return closeDialog != nullptr && closeDialog->isVisible() && floatingDialogHost->property("open").toBool();
	}());
	QVERIFY(!mainDialogHost->property("open").toBool());
	QVERIFY(!mainDialogHost->isVisible());
	QTest::keyClick(ballWin, Qt::Key_Escape);
	QTRY_VERIFY(f.workspace->dialog().isEmpty());
	QTRY_VERIFY(!floatingDialogHost->property("open").toBool());
	QTRY_VERIFY(!floatingDialogHost->isVisible());

	// 3) Clicking a history row resumes it into the mini panel foreground.
	QQuickItem* histRow = nullptr;
	QTRY_VERIFY([&] {
		histRow = findItem(historyList, [](QQuickItem* item) {
			return item->objectName() == u"floatingHistoryRow"_s
			       && item->isVisible()
			       && item->property("sessionId").toString() == u"hist_old"_s;
		});
		return histRow != nullptr;
	}());
	const QPoint histRowPt = histRow->mapToScene(QPointF(histRow->width() * 0.35, histRow->height() / 2.0)).toPoint();
	QTest::mouseMove(ballWin, histRowPt);
	QTest::mouseClick(ballWin, Qt::LeftButton, Qt::NoModifier, histRowPt, 20);
	QTRY_COMPARE(f.workspace->currentId(), u"hist_old"_s);
	QTRY_VERIFY(!sessionList->isVisible());

	// 4) Agent / Model / Variant dialogs open inside floatingDialogHost, fit ballWin width, apply selection, and restore composer focus.
	f.workspace->openSession(u"ses_a"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);
	QTRY_VERIFY(f.workspace->current() != nullptr && f.workspace->current()->composer()->variantAvailable());

	QQuickItem* pane = nullptr;
	QQuickItem* composerInput = nullptr;
	QTRY_VERIFY([&] {
		pane = findByTypePrefix(ballWin->contentItem(), "SessionPane");
		composerInput = qobject_cast<QQuickItem*>(ballWin->activeFocusItem());
		return pane != nullptr && pane->property("composerShown").toBool()
		       && composerInput != nullptr && composerInput->hasActiveFocus();
	}());
	const auto findChip = [&](const QString& iconName) -> QQuickItem* {
		return findItem(pane, [&iconName](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ComposerChip_QMLTYPE")
			       && item->property("iconName").toString() == iconName
			       && item->isVisible() && item->width() > 0.0;
		});
	};
	const auto waitDialogFits = [&](const char* dialogPrefix, QQuickItem*& dlgOut) {
		dlgOut = nullptr;
		QTRY_VERIFY([&] {
			dlgOut = findByTypePrefix(floatingDialogHost, dialogPrefix);
			return dlgOut != nullptr && dlgOut->isVisible() && floatingDialogHost->property("open").toBool();
		}());
		QVERIFY(!mainDialogHost->property("open").toBool());
		QQuickItem* dlgPanel = findByTypePrefix(dlgOut, "QQuickRectangle");
		QVERIFY(dlgPanel != nullptr);
		QVERIFY(dlgPanel->width() > 0.0 && dlgPanel->width() <= ballWin->width());
	};

	// Switch agent via agent chip -> AgentsDialog.
	QQuickItem* agentChip = nullptr;
	QTRY_VERIFY([&] {
		agentChip = findChip(u"agent"_s);
		return agentChip != nullptr;
	}());
	clickCenter(agentChip);
	QTRY_COMPARE(f.workspace->dialog(), u"agents"_s);
	QQuickItem* agentsDlg = nullptr;
	waitDialogFits("AgentsDialog_QMLTYPE", agentsDlg);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QQuickItem* agentsList = findByTypePrefix(agentsDlg, "PickList_QMLTYPE");
	QVERIFY(agentsList != nullptr);
	QTRY_COMPARE(agentsList->property("count").toInt(), 2);
	QTRY_COMPARE(agentsList->property("currentIndex").toInt(), 0);
	QTest::keyClick(ballWin, Qt::Key_Down);
	QTRY_COMPARE(agentsList->property("currentIndex").toInt(), 1);
	QTest::keyClick(ballWin, Qt::Key_Return);
	QTRY_VERIFY(f.workspace->dialog().isEmpty());
	QTRY_VERIFY(!floatingDialogHost->isVisible());
	QTRY_COMPARE(f.workspace->current()->composer()->agentName(), u"plan"_s);
	QTRY_VERIFY(composerInput->hasActiveFocus());

	// Switch model via model chip -> ModelsDialog.
	QQuickItem* modelChip = nullptr;
	QTRY_VERIFY([&] {
		modelChip = findChip(u"model"_s);
		return modelChip != nullptr;
	}());
	clickCenter(modelChip);
	QTRY_COMPARE(f.workspace->dialog(), u"models"_s);
	QQuickItem* modelsDlg = nullptr;
	waitDialogFits("ModelsDialog_QMLTYPE", modelsDlg);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QQuickItem* modelsList = findByTypePrefix(modelsDlg, "PickList_QMLTYPE");
	QVERIFY(modelsList != nullptr);
	QTRY_COMPARE(modelsList->property("count").toInt(), 2);
	QTRY_COMPARE(modelsList->property("currentIndex").toInt(), 0);
	QTest::keyClick(ballWin, Qt::Key_Down);
	QTRY_COMPARE(modelsList->property("currentIndex").toInt(), 1);
	QTest::keyClick(ballWin, Qt::Key_Return);
	QTRY_VERIFY(f.workspace->dialog().isEmpty());
	QTRY_VERIFY(!floatingDialogHost->isVisible());
	QTRY_COMPARE(f.workspace->current()->composer()->modelName(), u"p/Model Two"_s);
	QTRY_VERIFY(composerInput->hasActiveFocus());

	// Switch variant via variant chip -> VariantsDialog.
	QQuickItem* variantChip = nullptr;
	QTRY_VERIFY([&] {
		variantChip = findChip(u"variant"_s);
		return variantChip != nullptr;
	}());
	clickCenter(variantChip);
	QTRY_COMPARE(f.workspace->dialog(), u"variants"_s);
	QQuickItem* variantsDlg = nullptr;
	waitDialogFits("VariantsDialog_QMLTYPE", variantsDlg);
	if(QTest::currentTestFailed())
	{
		return;
	}
	QQuickItem* variantsList = findByTypePrefix(variantsDlg, "PickList_QMLTYPE");
	QVERIFY(variantsList != nullptr);
	QTRY_VERIFY(variantsList->hasActiveFocus());
	QTRY_COMPARE(variantsList->property("count").toInt(), 3);
	QTRY_COMPARE(variantsList->property("currentIndex").toInt(), 1);
	QTest::keyClick(ballWin, Qt::Key_Down);
	QTRY_COMPARE(variantsList->property("currentIndex").toInt(), 2);
	QTest::keyClick(ballWin, Qt::Key_Return);
	QTRY_VERIFY(f.workspace->dialog().isEmpty());
	QTRY_VERIFY(!floatingDialogHost->isVisible());
	QTRY_COMPARE(f.workspace->current()->composer()->variant(), u"high"_s);
	QTRY_VERIFY(composerInput->hasActiveFocus());

	QVERIFY2(warningSpy.isEmpty(), "Floating panel sessions and dialogs emitted QML warnings");
}

void TestMainWindow::observerModeHidesWriteControlsAndRendersWithoutWarnings()
{
	QTemporaryDir dir;
	FakeBackend fake;
	StubMainServer stub(fake);
	stub.setReadOnly(true);
	stub.add(u"ses_a"_s, 1);
	stub.add(u"ses_b"_s, 2);
	stub.setMessages(u"ses_a"_s, {QJsonObject{{u"id"_s, u"u1"_s},
	                                           {u"role"_s, u"user"_s},
	                                           {u"time"_s, 10},
	                                           {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Hi"_s}, {u"time"_s, 10}}}}}});

	refgui::cli::LaunchOptions options;
	options.directory = u"/work"_s;
	options.source = Backend::Mode::Remote{{fake.url(), u"observer"_s}};
	options.start = {.kind = refgui::cli::SessionStart::Kind::Attach, .sessionId = u"ses_a"_s};
	auto workspace = std::make_unique<Workspace>(options, dir.filePath(u"gui.json"_s));
	Workspace::setInstance(workspace.get());
	auto notifications = std::make_unique<refgui::notify::NotificationCenter>(workspace->connection().backend(),
	                                                                          refgui::notify::createPlatformNotifier());
	NotificationCenterForeign::instance = notifications.get();
	const auto cleanup = qScopeGuard([&] {
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		NotificationCenterForeign::instance = nullptr;
		Workspace::setInstance(nullptr);
	});
	QTRY_VERIFY(workspace->isReadOnly());
	QTRY_VERIFY(workspace->isSplitView());
	QTRY_COMPARE(workspace->tiles()->rowCount(), 2);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	QQuickItem* sidebar = findByTypePrefix(window->contentItem(), "Sidebar_QMLTYPE");
	QVERIFY(sidebar && !sidebar->isVisible() && qFuzzyIsNull(sidebar->width()));
	QQuickItem* expandBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"expandSidebarButton"_s; });
	QVERIFY(expandBtn && !expandBtn->isVisible());
	QQuickItem* newBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"newSessionButton"_s; });
	QVERIFY(newBtn && !newBtn->isVisible());

	QQuickItem* observerBadge = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"observerBadge"_s; });
	QVERIFY(observerBadge && observerBadge->isVisible());
	QQuickItem* badgeLabel = findByTypePrefix(observerBadge, "QQuickText");
	QVERIFY(badgeLabel && badgeLabel->property("text").toString() == u"Observer"_s);
	QVERIFY(observerBadge->mapToScene(QPointF(0.0, 0.0)).x() < window->width() / 2.0);
	const QPoint badgePt = observerBadge->mapToScene(QPointF(observerBadge->width() / 2.0, observerBadge->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, badgePt);
	QCoreApplication::processEvents();
	QVERIFY(workspace->dialog().isEmpty());

	QQuickItem* splitBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"splitViewButton"_s; });
	QVERIFY(splitBtn && !splitBtn->isVisible());
	QQuickItem* floatBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"floatingBallButton"_s; });
	QVERIFY(floatBtn && !floatBtn->isVisible());
	QQuickItem* notifyBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"notifyToggleButton"_s; });
	QVERIFY(notifyBtn && !notifyBtn->isVisible());

	QQuickItem* switchBackendBtn = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"switchBackendButton"_s; });
	QVERIFY(switchBackendBtn && switchBackendBtn->isVisible());
	QVERIFY(switchBackendBtn->mapToScene(QPointF(0.0, 0.0)).x() > window->width() / 2.0);

	QQuickItem* composerLoader = findItem(window->contentItem(), [](QQuickItem* item) { return item->objectName() == u"composerLoader"_s; });
	QVERIFY(composerLoader && !composerLoader->property("active").toBool());

	// Esc unzooms a zoomed tile in observer mode.
	workspace->zoomTile(u"ses_a"_s);
	QTRY_COMPARE(workspace->zoomedId(), u"ses_a"_s);
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(workspace->zoomedId().isEmpty());

	// Clicking switchBackendButton opens BackendDialog.
	const QPoint switchPt = switchBackendBtn->mapToScene(QPointF(switchBackendBtn->width() / 2.0, switchBackendBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, switchPt);
	QTRY_COMPARE(workspace->dialog(), u"backend"_s);
	workspace->closeDialog();
	QTRY_VERIFY(workspace->dialog().isEmpty());

	QVERIFY2(warningSpy.isEmpty(), "Observer mode Main.qml emitted QML warnings");
}

void TestMainWindow::compactionStreamRendersMarkdownWithoutWarnings()
{
	MainFixture f;

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 700);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	const QString reasoningMd = u"Step **bold** and `code`"_s;
	const QString summaryMd = u"## Summary\n\n- **Key** fact"_s;
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"compaction_stream"_s},
	                                      {u"reset"_s, true},
	                                      {u"model"_s, u"test-model"_s},
	                                      {u"note"_s, u"Compacting 10k tokens"_s},
	                                      {u"reasoning_delta"_s, reasoningMd},
	                                      {u"text_delta"_s, summaryMd},
	                                      {u"done"_s, false}}}});

	QQuickItem* block = nullptr;
	QTRY_VERIFY([&] {
		block = findByTypePrefix(window->contentItem(), "CompactionStreamBlock");
		return block != nullptr && block->property("shown").toBool() && block->property("expanded").toBool();
	}());

	const auto collectProse = [](QQuickItem* root, QList<QQuickItem*>& out) {
		const auto walk = [&](const auto& self, QQuickItem* item) -> void {
			if(QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE"))
			{
				out.append(item);
			}
			for(QQuickItem* child : item->childItems())
			{
				self(self, child);
			}
		};
		walk(walk, root);
	};

	QList<QQuickItem*> proseItems;
	QTRY_VERIFY([&] {
		proseItems.clear();
		collectProse(block, proseItems);
		return proseItems.size() == 2;
	}());

	QQuickItem* reasoningProse = nullptr;
	QQuickItem* summaryProse = nullptr;
	for(QQuickItem* item : proseItems)
	{
		const QString source = item->property("markdownSource").toString();
		if(source == reasoningMd)
		{
			reasoningProse = item;
		}
		else if(source == summaryMd)
		{
			summaryProse = item;
		}
	}
	QVERIFY(reasoningProse && summaryProse);
	QCOMPARE(reasoningProse->property("textFormat").toInt(), static_cast<int>(Qt::MarkdownText));
	QCOMPARE(summaryProse->property("textFormat").toInt(), static_cast<int>(Qt::MarkdownText));

	const auto hasBoldFragment = [](QTextDocument* doc) {
		for(QTextBlock tb = doc->begin(); tb.isValid(); tb = tb.next())
		{
			for(QTextBlock::iterator it = tb.begin(); !it.atEnd(); ++it)
			{
				const QTextFragment frag = it.fragment();
				if(frag.isValid() && frag.charFormat().fontWeight() >= QFont::Bold)
				{
					return true;
				}
			}
		}
		return false;
	};
	const auto hasHeadingLevel = [](QTextDocument* doc, int level) {
		for(QTextBlock tb = doc->begin(); tb.isValid(); tb = tb.next())
		{
			if(tb.blockFormat().headingLevel() == level)
			{
				return true;
			}
		}
		return false;
	};

	auto* reasoningDocWrap = reasoningProse->property("textDocument").value<QQuickTextDocument*>();
	auto* summaryDocWrap = summaryProse->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(reasoningDocWrap && reasoningDocWrap->textDocument());
	QVERIFY(summaryDocWrap && summaryDocWrap->textDocument());
	QTextDocument* reasoningDoc = reasoningDocWrap->textDocument();
	QTextDocument* summaryDoc = summaryDocWrap->textDocument();

	QTRY_VERIFY([&] {
		const QString plain = reasoningDoc->toPlainText();
		return plain.contains(u"Step bold and code"_s) && !plain.contains(u"**"_s) && !plain.contains(u"`"_s) && hasBoldFragment(reasoningDoc);
	}());
	QTRY_VERIFY([&] {
		const QString plain = summaryDoc->toPlainText();
		return plain.contains(u"Summary"_s) && plain.contains(u"Key fact"_s) && !plain.contains(u"##"_s) && !plain.contains(u"**"_s)
		       && hasHeadingLevel(summaryDoc, 2) && hasBoldFragment(summaryDoc);
	}());

	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"compaction_stream"_s}, {u"done"_s, true}}}});
	QTRY_VERIFY(!block->property("shown").toBool());

	QVERIFY2(warningSpy.isEmpty(), "CompactionStreamBlock Markdown rendering emitted QML warnings");
}

void TestMainWindow::sessionLabelsUpdateDynamicallyOnTitleChange()
{
	MainFixture f;
	f.stub.setSession(u"ses_a"_s, sessionInfoJson(u"ses_a"_s, {.name = u"alpha"_s, .title = u"Alpha V1"_s, .createdAt = 1}));
	f.stub.setSession(u"ses_b"_s, sessionInfoJson(u"ses_b"_s, {.name = u"beta"_s, .title = u"Beta V1"_s, .createdAt = 2}));
	const auto makeToolPart = [](const QString& callId, const QString& name, const QJsonObject& input, const QString& output, const QJsonObject& meta) {
		return QJsonObject{{u"type"_s, u"tool"_s},
		                   {u"call_id"_s, callId},
		                   {u"name"_s, name},
		                   {u"purpose"_s, u"Cross session"_s},
		                   {u"input"_s, input},
		                   {u"state"_s, u"done"_s},
		                   {u"output"_s, output},
		                   {u"meta"_s, meta},
		                   {u"time"_s, 1}};
	};
	f.stub.setMessages(
		u"ses_a"_s,
		QJsonArray{
			QJsonObject{{u"id"_s, u"m_peer"_s},
	                    {u"role"_s, u"user"_s},
	                    {u"time"_s, 1},
	                    {u"source"_s, QJsonObject{{u"kind"_s, u"peer"_s}, {u"from_id"_s, u"ses_b"_s}, {u"from_name"_s, u"beta"_s}, {u"msg_id"_s, u"mp1"_s}}},
	                    {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Peer body"_s}, {u"time"_s, 1}}}}},
			QJsonObject{{u"id"_s, u"m_spawn"_s},
	                    {u"role"_s, u"user"_s},
	                    {u"time"_s, 2},
	                    {u"source"_s, QJsonObject{{u"kind"_s, u"spawn"_s}, {u"from_id"_s, u"ses_b"_s}, {u"from_name"_s, u"beta"_s}}},
	                    {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Spawn body"_s}, {u"time"_s, 2}}}}},
			QJsonObject{{u"id"_s, u"m_missing"_s},
	                    {u"role"_s, u"user"_s},
	                    {u"time"_s, 3},
	                    {u"source"_s, QJsonObject{{u"kind"_s, u"peer"_s}, {u"from_id"_s, u"ses_missing"_s}, {u"from_name"_s, u"ghost"_s}, {u"msg_id"_s, u"mp2"_s}}},
	                    {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Missing body"_s}, {u"time"_s, 3}}}}},
			QJsonObject{{u"id"_s, u"m_tools"_s},
	                    {u"role"_s, u"assistant"_s},
	                    {u"time"_s, 4},
	                    {u"time_end"_s, 5},
	                    {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
	                    {u"parts"_s, QJsonArray{makeToolPart(u"c_send"_s, u"send_message"_s,
	                                                         QJsonObject{{u"to"_s, u"beta"_s}, {u"message"_s, u"hello"_s}},
	                                                         u"Delivered to \"beta\" (ses_b). Message id m1."_s,
	                                                         QJsonObject{{u"session_id"_s, u"ses_b"_s}, {u"message_id"_s, u"m1"_s}}),
	                                            makeToolPart(u"c_create"_s, u"create_session"_s,
	                                                         QJsonObject{{u"name"_s, u"beta"_s}, {u"agent"_s, u"build"_s}, {u"prompt"_s, u"go"_s}},
	                                                         u"Created session \"beta\" (id ses_b)."_s,
	                                                         QJsonObject{{u"session_id"_s, u"ses_b"_s}}),
	                                            makeToolPart(u"c_bash"_s, u"bash"_s,
	                                                         QJsonObject{{u"command"_s, u"echo hi"_s}},
	                                                         u"hi"_s,
	                                                         QJsonObject{})}}},
		});
	f.stub.broadcastSessions();
	QTRY_COMPARE(f.workspace->knownSessions().value(u"labels"_s).toMap().value(u"ses_b"_s).toString(), u"Beta V1"_s);

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1100, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	// Trigger reload via reopen so the updated stub messages are definitely loaded.
	f.workspace->openSession(u"ses_b"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_b"_s);
	f.workspace->openSession(u"ses_a"_s);
	QTRY_COMPARE(f.workspace->currentId(), u"ses_a"_s);

	QJsonArray queued;
	queued.append(QJsonObject{{u"id"_s, u"q_peer"_s},
	                          {u"role"_s, u"user"_s},
	                          {u"time"_s, 10},
	                          {u"source"_s, QJsonObject{{u"kind"_s, u"peer"_s}, {u"from_id"_s, u"ses_b"_s}, {u"from_name"_s, u"beta"_s}, {u"msg_id"_s, u"qm1"_s}}},
	                          {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Queued peer"_s}, {u"time"_s, 10}}}}});
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"queue"_s}, {u"messages"_s, queued}}}});

	auto findUserBlockBySender = [&](const QString& source, const QString& senderId) {
		return findItem(window->contentItem(), [&](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("UserBlock_QMLTYPE")
			       && item->property("source").toString() == source
			       && item->property("senderId").toString() == senderId;
		});
	};
	auto findToolBlockByCallId = [&](const QString& callId) {
		return findItem(window->contentItem(), [&](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ToolBlock_QMLTYPE")
			       && item->property("callId").toString() == callId;
		});
	};
	auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	auto senderLinkText = [&](QQuickItem* userBlock) {
		QQuickItem* link = findByName(userBlock, u"sessionMessageSenderLink"_s);
		QQuickItem* label = link ? findByTypePrefix(link, "QQuickText") : nullptr;
		return label ? label->property("text").toString() : QString();
	};

	QQuickItem* peerBlock = nullptr;
	QQuickItem* spawnBlock = nullptr;
	QQuickItem* missingBlock = nullptr;
	QQuickItem* sendBlock = nullptr;
	QQuickItem* createBlock = nullptr;
	QQuickItem* bashBlock = nullptr;
	QQuickItem* queueRow = nullptr;
	QTRY_VERIFY([&] {
		peerBlock = findUserBlockBySender(u"peer"_s, u"ses_b"_s);
		spawnBlock = findUserBlockBySender(u"spawn"_s, u"ses_b"_s);
		missingBlock = findUserBlockBySender(u"peer"_s, u"ses_missing"_s);
		sendBlock = findToolBlockByCallId(u"c_send"_s);
		createBlock = findToolBlockByCallId(u"c_create"_s);
		bashBlock = findToolBlockByCallId(u"c_bash"_s);
		queueRow = findByTypePrefix(window->contentItem(), "QueueRow");
		return peerBlock && spawnBlock && missingBlock && sendBlock && createBlock && bashBlock && queueRow;
	}());

	QVERIFY(QMetaObject::invokeMethod(sendBlock, "toggleExpanded"));
	QTRY_VERIFY(sendBlock->property("open").toBool() && !sendBlock->property("folding").toBool());
	QQuickItem* sendBody = findByTypePrefix(sendBlock, "SessionBody_QMLTYPE");
	QQuickItem* sendLink = findByName(sendBlock, u"sessionToolTargetLink"_s);
	QVERIFY(sendBody && sendLink);
	QQuickItem* sendLinkText = findByTypePrefix(sendLink, "QQuickText");
	QVERIFY(sendLinkText);

	QTRY_COMPARE(senderLinkText(peerBlock), u"Beta V1"_s);
	QTRY_COMPARE(senderLinkText(spawnBlock), u"Beta V1"_s);
	QTRY_COMPARE(senderLinkText(missingBlock), u"ghost"_s);
	QTRY_COMPARE(sendBody->property("who").toString(), u"Beta V1"_s);
	QTRY_COMPARE(sendLinkText->property("text").toString(), u"Beta V1"_s);
	QTRY_COMPARE(sendBlock->property("detail").toString(), u"\u2192 Beta V1"_s);
	QTRY_COMPARE(createBlock->property("detail").toString(), u"Beta V1 (build)"_s);
	QCOMPARE(bashBlock->property("detail").toString(), u"$ echo hi"_s);
	QTRY_COMPARE(queueRow->property("senderText").toString(), u"from Beta V1"_s);

	// Rename ses_b dynamically; all live bindings must update without rebuilding delegates.
	f.stub.setSession(u"ses_b"_s, sessionInfoJson(u"ses_b"_s, {.name = u"beta"_s, .title = u"Beta V2"_s, .createdAt = 2}));
	f.stub.broadcastSessions();

	QTRY_COMPARE(senderLinkText(peerBlock), u"Beta V2"_s);
	QTRY_COMPARE(senderLinkText(spawnBlock), u"Beta V2"_s);
	QCOMPARE(senderLinkText(missingBlock), u"ghost"_s);
	QTRY_COMPARE(sendBody->property("who").toString(), u"Beta V2"_s);
	QTRY_COMPARE(sendLinkText->property("text").toString(), u"Beta V2"_s);
	QTRY_COMPARE(sendBlock->property("detail").toString(), u"\u2192 Beta V2"_s);
	QTRY_COMPARE(createBlock->property("detail").toString(), u"Beta V2 (build)"_s);
	QCOMPARE(bashBlock->property("detail").toString(), u"$ echo hi"_s);
	QTRY_COMPARE(queueRow->property("senderText").toString(), u"from Beta V2"_s);

	// Verify SessionEvent::Info for attached ses_a also updates knownSessions.labels directly.
	QJsonObject sesAInfo = sessionInfoJson(u"ses_a"_s, {.name = u"alpha"_s, .title = u"Alpha V2"_s, .createdAt = 1});
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, sesAInfo}}}});
	QTRY_COMPARE(f.workspace->knownSessions().value(u"labels"_s).toMap().value(u"ses_a"_s).toString(), u"Alpha V2"_s);

	QVERIFY2(warningSpy.isEmpty(), "Dynamic session label sync emitted QML warnings");
}

void TestMainWindow::goalInjectionRendersCollapsedAndExpandsAsMarkdownWithoutWarnings()
{
	MainFixture f;
	const QString goalSnapshot = u"<session_goal>\n<text>\n**Important** goal\n</text>\n<file path=\"/repo/spec&amp;plan.md\">\n# Spec\nDetails\n</file>\n<file path=\"/repo/empty.md\">\n</file>\n</session_goal>"_s;
	const QJsonObject goalCtx{
		{u"text"_s, goalSnapshot},
		{u"images"_s, QJsonArray{
			QJsonObject{{u"mime"_s, u"image/png"_s}, {u"data"_s, QString()}, {u"id"_s, u"img_g1"_s}},
			QJsonObject{{u"mime"_s, u"image/png"_s}, {u"data"_s, QString()}, {u"id"_s, u"img_g2"_s}},
		}},
	};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"u_goal"_s},
	                                                               {u"role"_s, u"user"_s},
	                                                               {u"time"_s, 200},
	                                                               {u"goal_context"_s, goalCtx},
	                                                               {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"hello"_s}}}}}}}}});
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"u_spawn_goal"_s},
	                                                               {u"role"_s, u"user"_s},
	                                                               {u"time"_s, 210},
	                                                               {u"source"_s, QJsonObject{{u"kind"_s, u"spawn"_s}, {u"from_id"_s, u"ses_b"_s}, {u"from_name"_s, u"beta"_s}}},
	                                                               {u"goal_context"_s, goalCtx},
	                                                               {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"spawn task"_s}}}}}}}}});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 700);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	const auto findByName = [](QQuickItem* root, const QString& name) {
		const auto walk = [&](const auto& self, QQuickItem* item) -> QQuickItem* {
			if(item->objectName() == name)
			{
				return item;
			}
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = self(self, child))
				{
					return found;
				}
			}
			return nullptr;
		};
		return walk(walk, root);
	};
	const auto findAllVisibleByName = [](QQuickItem* root, const QString& name) {
		QList<QQuickItem*> found;
		const auto walk = [&](const auto& self, QQuickItem* item) -> void {
			if(item->objectName() == name && item->isVisible())
			{
				found.append(item);
			}
			for(QQuickItem* child : item->childItems())
			{
				self(self, child);
			}
		};
		walk(walk, root);
		return found;
	};

	QQuickItem* userBlock = nullptr;
	QTRY_VERIFY([&] {
		userBlock = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("UserBlock_QMLTYPE")
			       && item->property("messageId").toString() == u"u_goal"_s;
		});
		return userBlock != nullptr;
	}());
	QCOMPARE(userBlock->property("content").toString(), u"hello"_s);
	QCOMPARE(userBlock->property("goalImageCount").toInt(), 2);

	QQuickItem* indicator = findByName(userBlock, u"goalContextIndicator"_s);
	QQuickItem* toggle = findByName(userBlock, u"goalContextToggle"_s);
	QQuickItem* panel = findByName(userBlock, u"goalContextPanel"_s);
	QVERIFY(indicator && toggle && panel);
	QVERIFY(indicator->isVisible());
	QVERIFY(!panel->isVisible());
	QCOMPARE(findByName(userBlock, u"goalContextText"_s), nullptr); // lazy-loaded only on expand

	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, toggle->mapToScene(QPointF(toggle->width() / 2.0, toggle->height() / 2.0)).toPoint());
	QList<QQuickItem*> goalProses;
	QList<QQuickItem*> goalPaths;
	QList<QQuickItem*> goalEntries;
	QTRY_VERIFY([&] {
		goalProses = findAllVisibleByName(userBlock, u"goalContextText"_s);
		goalPaths = findAllVisibleByName(userBlock, u"goalEntryPath"_s);
		goalEntries = findAllVisibleByName(userBlock, u"goalEntry"_s);
		return panel->isVisible() && goalProses.size() == 1 && goalPaths.size() == 2 && goalEntries.size() == 3;
	}());
	QCOMPARE(goalPaths.at(0)->property("text").toString(), u"/repo/spec&plan.md"_s);
	QCOMPARE(goalPaths.at(1)->property("text").toString(), u"/repo/empty.md"_s);
	QCOMPARE(goalEntries.at(0)->property("foldable").toBool(), false);
	QCOMPARE(goalEntries.at(1)->property("foldable").toBool(), true);
	QCOMPARE(goalEntries.at(1)->property("expanded").toBool(), false);
	QCOMPARE(goalEntries.at(2)->property("foldable").toBool(), false);
	const QVariantList firstGoalSegments = goalProses.at(0)->property("segments").toList();
	QCOMPARE(firstGoalSegments.size(), 1);
	QCOMPARE(firstGoalSegments.at(0).toMap().value(u"kind"_s).toString(), u"markdown"_s);
	QCOMPARE(firstGoalSegments.at(0).toMap().value(u"content"_s).toString(), u"**Important** goal"_s);

	const auto hasBold = [](QTextDocument* doc, const QString& needle) {
		for(QTextBlock tb = doc->begin(); tb.isValid(); tb = tb.next())
		{
			for(auto it = tb.begin(); !it.atEnd(); ++it)
			{
				if(it.fragment().text().contains(needle) && it.fragment().charFormat().fontWeight() >= QFont::Bold)
				{
					return true;
				}
			}
		}
		return false;
	};
	QQuickItem* firstGoalProse = nullptr;
	QTRY_VERIFY([&] {
		firstGoalProse = findByTypePrefix(goalProses.at(0), "ProseText_QMLTYPE");
		return firstGoalProse != nullptr;
	}());
	QCOMPARE(firstGoalProse->property("textFormat").toInt(), static_cast<int>(Qt::MarkdownText));
	QCOMPARE(firstGoalProse->property("markdownSource").toString(), u"**Important** goal"_s);
	auto* textDoc = firstGoalProse->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(textDoc && textDoc->textDocument());
	QTRY_VERIFY(hasBold(textDoc->textDocument(), u"Important"_s));
	QVERIFY(!textDoc->textDocument()->toPlainText().contains(u"<session_goal>"_s));
	QVERIFY(!textDoc->textDocument()->toPlainText().contains(u"<text>"_s));

	QQuickItem* fileHeader = findByName(goalEntries.at(1), u"goalEntryHeader"_s);
	QVERIFY(fileHeader && fileHeader->isVisible());
	QTRY_VERIFY(fileHeader->width() > 0.0 && fileHeader->height() > 0.0 && panel->height() > 0.0);
	QQuickItem* chatView = findByTypePrefix(window->contentItem(), "ChatView");
	QVERIFY(chatView);
	auto* chatContentItem = chatView->property("contentItem").value<QQuickItem*>();
	QVERIFY(chatContentItem);
	// A loaded header can have a size before its Column has moved it below the prose and resized the clipped row.
	const auto entriesPlaced = [&] {
		const auto* first = goalEntries.at(0);
		const auto* file = goalEntries.at(1);
		const auto* last = goalEntries.at(2);
		return first->height() > 0 && file->height() >= fileHeader->height() && last->height() > 0
		       && file->y() >= first->y() + first->height() && last->y() >= file->y() + file->height()
		       && last->mapToItem(panel, QPointF(0, last->height())).y() <= panel->height()
		       && panel->mapToItem(userBlock, QPointF(0, panel->height())).y() <= userBlock->height();
	};
	QTRY_VERIFY(entriesPlaced());
	const auto clickInChat = [&](QQuickItem* target) {
		QVERIFY(QMetaObject::invokeMethod(chatView, "forceLayout"));
		const auto center = [target] { return target->mapToScene(target->boundingRect().center()).toPoint(); };
		const auto inChatViewport = [&] {
			const QPointF point = center();
			if(!target->isVisible() || !target->isEnabled() || !target->contains(target->mapFromScene(point)))
				return false;
			for(auto* parent = target->parentItem(); parent; parent = parent->parentItem())
			{
				if(parent->clip() && !parent->contains(parent->mapFromScene(point)))
					return false;
			}
			const qreal minVisibleY = chatView->property("atYBeginning").toBool() ? 4.0 : 48.0;
			return chatView->boundingRect().adjusted(4, minVisibleY, -4, -4).contains(chatView->mapFromScene(point))
			       && window->contentItem()->contains(point);
		};
		if(!inChatViewport() || (chatView->property("following").toBool() && !chatView->property("atYEnd").toBool()))
		{
			chatView->setProperty("following", false);
			QVERIFY(QMetaObject::invokeMethod(chatView, "stopScrollMotion"));
			const qreal targetY = target->mapToItem(chatContentItem, QPointF(0.0, 0.0)).y();
			const qreal minY = chatView->property("minContentY").toReal();
			const qreal maxY = chatView->property("maxContentY").toReal();
			const qreal desiredY = std::clamp(targetY - 64.0, minY, maxY);
			QVERIFY(QMetaObject::invokeMethod(chatView, "scrollTo", Q_ARG(QVariant, desiredY), Q_ARG(QVariant, false)));
		}
		QTRY_VERIFY(inChatViewport());
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, center());
	};
	const qreal collapsedPanelHeight = panel->height();
	clickInChat(fileHeader);
	QTRY_VERIFY(goalEntries.at(1)->property("expanded").toBool());
	QTRY_COMPARE(findAllVisibleByName(userBlock, u"goalContextText"_s).size(), 2);
	QTRY_VERIFY(panel->height() > collapsedPanelHeight);
	QTRY_VERIFY(entriesPlaced());
	goalProses = findAllVisibleByName(userBlock, u"goalContextText"_s);
	const QVariantList secondGoalSegments = goalProses.at(1)->property("segments").toList();
	QCOMPARE(secondGoalSegments.size(), 1);
	QCOMPARE(secondGoalSegments.at(0).toMap().value(u"kind"_s).toString(), u"markdown"_s);
	QCOMPARE(secondGoalSegments.at(0).toMap().value(u"content"_s).toString(), u"# Spec\nDetails"_s);
	QQuickItem* secondGoalProse = nullptr;
	QTRY_VERIFY([&] {
		secondGoalProse = findByTypePrefix(goalProses.at(1), "ProseText_QMLTYPE");
		return secondGoalProse != nullptr;
	}());
	QCOMPARE(secondGoalProse->property("textFormat").toInt(), static_cast<int>(Qt::MarkdownText));
	auto* fileDoc = secondGoalProse->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(fileDoc && fileDoc->textDocument());
	QTRY_VERIFY(fileDoc->textDocument()->toPlainText().contains(u"Spec"_s));
	QVERIFY(!fileDoc->textDocument()->toPlainText().contains(u"<file"_s));

	clickInChat(fileHeader);
	QTRY_VERIFY(!goalEntries.at(1)->property("expanded").toBool());
	QTRY_COMPARE(findAllVisibleByName(userBlock, u"goalContextText"_s).size(), 1);
	QTRY_VERIFY(std::abs(panel->height() - collapsedPanelHeight) <= 1.0);
	QTRY_VERIFY(entriesPlaced());

	QQuickItem* spawnBlock = nullptr;
	QTRY_VERIFY([&] {
		spawnBlock = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("UserBlock_QMLTYPE")
			       && item->property("messageId").toString() == u"u_spawn_goal"_s;
		});
		return spawnBlock != nullptr;
	}());

	// The goal is this session's own, not the sender's: a spawn message gets the same chip outside
	// the bubble as a human message, with no header icon and no embedded card.
	QQuickItem* spawnIndicator = findByName(spawnBlock, u"goalContextIndicator"_s);
	QQuickItem* spawnToggle = findByName(spawnBlock, u"goalContextToggle"_s);
	QQuickItem* spawnPanel = findByName(spawnBlock, u"goalContextPanel"_s);
	QVERIFY(spawnIndicator && spawnToggle && spawnPanel);
	QVERIFY(spawnIndicator->isVisible());
	QVERIFY(!spawnPanel->isVisible());
	QCOMPARE(findByName(spawnBlock, u"sessionHeaderGoalIcon"_s), nullptr);
	QCOMPARE(findByName(spawnBlock, u"embeddedGoalSection"_s), nullptr);
	QCOMPARE(findByName(spawnBlock, u"goalContextText"_s), nullptr);
	QTRY_VERIFY(spawnBlock->height() > 0.0);

	clickInChat(spawnToggle);
	QList<QQuickItem*> spawnGoalProses;
	QList<QQuickItem*> spawnGoalPaths;
	QList<QQuickItem*> spawnGoalEntries;
	QTRY_VERIFY([&] {
		spawnGoalProses = findAllVisibleByName(spawnBlock, u"goalContextText"_s);
		spawnGoalPaths = findAllVisibleByName(spawnBlock, u"goalEntryPath"_s);
		spawnGoalEntries = findAllVisibleByName(spawnBlock, u"goalEntry"_s);
		return spawnPanel->isVisible()
		       && spawnGoalProses.size() == 1
		       && spawnGoalPaths.size() == 2
		       && spawnGoalEntries.size() == 3;
	}());
	// Opening the chip leaves the message itself folded.
	QVERIFY(!spawnBlock->property("expanded").toBool());
	QCOMPARE(spawnGoalPaths.at(0)->property("text").toString(), u"/repo/spec&plan.md"_s);
	QCOMPARE(spawnGoalPaths.at(1)->property("text").toString(), u"/repo/empty.md"_s);
	QCOMPARE(spawnGoalEntries.at(0)->property("foldable").toBool(), false);
	QCOMPARE(spawnGoalEntries.at(1)->property("foldable").toBool(), true);
	QCOMPARE(spawnGoalEntries.at(1)->property("expanded").toBool(), false);
	QCOMPARE(spawnGoalEntries.at(2)->property("foldable").toBool(), false);
	const QVariantList spawnGoalSegments = spawnGoalProses.at(0)->property("segments").toList();
	QCOMPARE(spawnGoalSegments.size(), 1);
	QCOMPARE(spawnGoalSegments.at(0).toMap().value(u"kind"_s).toString(), u"markdown"_s);
	QCOMPARE(spawnGoalSegments.at(0).toMap().value(u"content"_s).toString(), u"**Important** goal"_s);
	QQuickItem* spawnGoalProse = nullptr;
	QTRY_VERIFY([&] {
		spawnGoalProse = findByTypePrefix(spawnGoalProses.at(0), "ProseText_QMLTYPE");
		return spawnGoalProse != nullptr;
	}());
	QCOMPARE(spawnGoalProse->property("textFormat").toInt(), static_cast<int>(Qt::MarkdownText));
	auto* spawnTextDoc = spawnGoalProse->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(spawnTextDoc && spawnTextDoc->textDocument());
	QTRY_VERIFY(hasBold(spawnTextDoc->textDocument(), u"Important"_s));

	const qreal spawnPanelHeight = spawnPanel->height();
	const qreal spawnBlockHeight = spawnBlock->height();
	QVERIFY(spawnGoalEntries.at(1)->setProperty("expanded", true));
	QTRY_VERIFY([&] {
		spawnGoalProses = findAllVisibleByName(spawnBlock, u"goalContextText"_s);
		return spawnGoalProses.size() == 2
		       && spawnPanel->height() > spawnPanelHeight
		       && spawnBlock->height() > spawnBlockHeight;
	}());

	// Unfolding the message keeps the chip in place and the card open.
	QVERIFY(QMetaObject::invokeMethod(spawnBlock, "toggleExpanded"));
	QTRY_VERIFY(spawnBlock->property("expanded").toBool() && !spawnBlock->property("folding").toBool());
	QTRY_VERIFY(findAllVisibleByName(spawnBlock, u"goalContextText"_s).size() == 2);
	QVERIFY(spawnIndicator->isVisible());
	QCOMPARE(findByName(spawnBlock, u"embeddedGoalSection"_s), nullptr);

	// A compaction summary keeps the goal embedded in its own section above the summary text.
	// Sent only after the clicks above: with the summary already in the transcript, the
	// file-header click missed on the Windows runner.
	const QString summary = u"## Summary\nOlder context was replaced."_s;
	const QString tasks = u"- [ ] Waiting\n- [~] Working\n- [x] Done\n- [-] Cancelled"_s;
	const QString raw = u"[Context compacted. Summary of the conversation so far:]\n\n"_s + summary
	    + u"\n\n[Todo list at compaction time (may be stale or inaccurate; prefer the summary above):]\n\n"_s
	    + tasks + u"\n\n[Continue from here.]"_s;
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"u_comp_goal"_s},
	                                                               {u"role"_s, u"user"_s},
	                                                               {u"time"_s, 220},
	                                                               {u"source"_s, QJsonObject{{u"kind"_s, u"compaction"_s}}},
	                                                               {u"goal_context"_s, goalCtx},
	                                                               {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, raw}}}}}}}}});

	QQuickItem* compactionBlock = nullptr;
	QTRY_VERIFY([&] {
		compactionBlock = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("UserBlock_QMLTYPE")
			       && item->property("messageId").toString() == u"u_comp_goal"_s;
		});
		return compactionBlock != nullptr;
	}());
	QQuickItem* compactionIndicator = findByName(compactionBlock, u"goalContextIndicator"_s);
	QVERIFY(compactionIndicator && !compactionIndicator->isVisible());
	QCOMPARE(findByName(compactionBlock, u"embeddedGoalSection"_s), nullptr);
	QVERIFY(QMetaObject::invokeMethod(compactionBlock, "toggleExpanded"));
	QQuickItem* compactionSection = nullptr;
	QList<QQuickItem*> compactionGoalEntries;
	QTRY_VERIFY([&] {
		compactionSection = findByName(compactionBlock, u"embeddedGoalSection"_s);
		compactionGoalEntries = findAllVisibleByName(compactionBlock, u"goalEntry"_s);
		return compactionSection && compactionSection->isVisible()
		       && !compactionBlock->property("folding").toBool()
		       && compactionGoalEntries.size() == 3
		       && findAllVisibleByName(compactionBlock, u"goalEntryPath"_s).size() == 2;
	}());
	QCOMPARE(compactionBlock->property("content").toString(), raw);
	const QVariantList segments = compactionBlock->property("richBlocks").toList();
	QCOMPARE(segments.size(), 1);
	QCOMPARE(segments.first().toMap().value(u"content"_s).toString(), summary + u"\n\n"_s + tasks);
	QTRY_COMPARE(findAllVisibleByName(compactionBlock, u"taskDecoration"_s).size(), 2);
	const auto decorations = findAllVisibleByName(compactionBlock, u"taskDecoration"_s);
	QCOMPARE(std::ranges::count_if(decorations, [](const auto* item) { return item->property("progress").toBool(); }), 1);
	QCOMPARE(compactionGoalEntries.at(1)->property("foldable").toBool(), true);
	const qreal compactionSectionHeight = compactionSection->height();
	QVERIFY(compactionGoalEntries.at(1)->setProperty("expanded", true));
	QTRY_VERIFY(compactionSection->height() > compactionSectionHeight
	            && findAllVisibleByName(compactionBlock, u"goalContextText"_s).size() == 2);
	QVERIFY2(warningSpy.isEmpty(), "Goal injection panel emitted QML warnings");
}

void TestMainWindow::instructionsBlockRendersDedicatedPillAndExpandsAsMarkdownWithoutWarnings()
{
	MainFixture f;
	const QString instrText = u"Loaded directory instructions for files read in this turn:\n"
	                          "<instructions path=\"/home/user/project/src/AGENTS.md\">\n"
	                          "Keep **parser** pure.\n"
	                          "</instructions>\n\n"
	                          "<instructions path=\"/home/user/project/gui/CLAUDE.md\" omitted=\"budget_exceeded\" bytes=\"70000\">\n"
	                          "Epoch dynamic instruction budget exceeded.\n"
	                          "</instructions>"_s;
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"u_instr"_s},
	                                                               {u"role"_s, u"user"_s},
	                                                               {u"time"_s, 210},
	                                                               {u"source"_s, QJsonObject{{u"kind"_s, u"instructions"_s},
	                                                                                        {u"paths"_s, QJsonArray{u"/home/user/project/src/AGENTS.md"_s, u"/home/user/project/gui/CLAUDE.md"_s}}}},
	                                                               {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, instrText}}}}}}}}});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 700);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	const auto findByName = [](QQuickItem* root, const QString& name) {
		const auto walk = [&](const auto& self, QQuickItem* item) -> QQuickItem* {
			if(item->objectName() == name)
			{
				return item;
			}
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = self(self, child))
				{
					return found;
				}
			}
			return nullptr;
		};
		return walk(walk, root);
	};
	const auto findAllVisibleByName = [](QQuickItem* root, const QString& name) {
		QList<QQuickItem*> found;
		const auto walk = [&](const auto& self, QQuickItem* item) -> void {
			if(item->objectName() == name && item->isVisible())
			{
				found.append(item);
			}
			for(QQuickItem* child : item->childItems())
			{
				self(self, child);
			}
		};
		walk(walk, root);
		return found;
	};

	QQuickItem* userBlock = nullptr;
	QTRY_VERIFY([&] {
		userBlock = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("UserBlock_QMLTYPE")
			       && item->property("messageId").toString() == u"u_instr"_s;
		});
		return userBlock != nullptr;
	}());
	QCOMPARE(userBlock->property("source").toString(), u"instructions"_s);
	QCOMPARE(userBlock->property("hasMarker").toBool(), false); // never reuses Reminder

	QQuickItem* indicator = findByName(userBlock, u"instructionsIndicator"_s);
	QQuickItem* toggle = findByName(userBlock, u"instructionsToggle"_s);
	QQuickItem* summary = findByName(userBlock, u"instructionsSummaryText"_s);
	QQuickItem* panel = findByName(userBlock, u"instructionsPanel"_s);
	QVERIFY(indicator && toggle && summary && panel);
	QVERIFY(indicator->isVisible());
	QVERIFY(!panel->isVisible());
	QCOMPARE(summary->property("text").toString(), u"src/AGENTS.md +1"_s);
	QCOMPARE(findByName(userBlock, u"instructionEntryText"_s), nullptr); // lazy-loaded only on expand

	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, toggle->mapToScene(QPointF(toggle->width() / 2.0, toggle->height() / 2.0)).toPoint());
	QList<QQuickItem*> paths;
	QList<QQuickItem*> badges;
	QList<QQuickItem*> bodies;
	QTRY_VERIFY([&] {
		paths = findAllVisibleByName(userBlock, u"instructionEntryPath"_s);
		badges = findAllVisibleByName(userBlock, u"instructionEntryOmittedBadge"_s);
		bodies = findAllVisibleByName(userBlock, u"instructionEntryText"_s);
		return panel->isVisible() && paths.size() == 2 && badges.size() == 1 && bodies.size() == 2;
	}());
	QCOMPARE(paths.at(0)->property("text").toString(), u"/home/user/project/src/AGENTS.md"_s);
	QCOMPARE(paths.at(1)->property("text").toString(), u"/home/user/project/gui/CLAUDE.md"_s);
	const QVariantList firstInstrSegments = bodies.at(0)->property("segments").toList();
	QCOMPARE(firstInstrSegments.size(), 1);
	QCOMPARE(firstInstrSegments.at(0).toMap().value(u"kind"_s).toString(), u"markdown"_s);
	QCOMPARE(firstInstrSegments.at(0).toMap().value(u"content"_s).toString(), u"Keep **parser** pure."_s);
	const auto hasBold = [](QTextDocument* doc, const QString& needle) {
		for(QTextBlock tb = doc->begin(); tb.isValid(); tb = tb.next())
		{
			for(auto it = tb.begin(); !it.atEnd(); ++it)
			{
				if(it.fragment().text().contains(needle) && it.fragment().charFormat().fontWeight() >= QFont::Bold)
				{
					return true;
				}
			}
		}
		return false;
	};
	QQuickItem* firstInstrProse = nullptr;
	QTRY_VERIFY([&] {
		firstInstrProse = findByTypePrefix(bodies.at(0), "ProseText_QMLTYPE");
		return firstInstrProse != nullptr;
	}());
	QCOMPARE(firstInstrProse->property("textFormat").toInt(), static_cast<int>(Qt::MarkdownText));
	QCOMPARE(firstInstrProse->property("markdownSource").toString(), u"Keep **parser** pure."_s);
	auto* firstDoc = firstInstrProse->property("textDocument").value<QQuickTextDocument*>();
	QVERIFY(firstDoc && firstDoc->textDocument());
	QTRY_VERIFY(hasBold(firstDoc->textDocument(), u"parser"_s));
	QVERIFY(!firstDoc->textDocument()->toPlainText().contains(u"<instructions"_s));
	QVERIFY2(warningSpy.isEmpty(), "Instructions block emitted QML warnings");
}

void TestMainWindow::sessionToolGoalSectionRendersInCreateAndResumeWithoutWarnings()
{
	MainFixture f;
	const auto makeToolPart = [](const QString& callId, const QString& name, const QJsonObject& input, const QString& output, const QJsonObject& meta) {
		return QJsonObject{{u"type"_s, u"tool"_s},
		                   {u"call_id"_s, callId},
		                   {u"name"_s, name},
		                   {u"purpose"_s, u"Cross session"_s},
		                   {u"input"_s, input},
		                   {u"state"_s, u"done"_s},
		                   {u"output"_s, output},
		                   {u"meta"_s, meta},
		                   {u"time"_s, 1}};
	};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"a_goals"_s},
	                                                               {u"role"_s, u"assistant"_s},
	                                                               {u"time"_s, 300},
	                                                               {u"time_end"_s, 301},
	                                                               {u"parts"_s, QJsonArray{
	                                                                   makeToolPart(u"c_create_goal"_s, u"create_session"_s,
	                                                                                QJsonObject{{u"name"_s, u"worker"_s},
	                                                                                            {u"prompt"_s, u"Implement feature"_s},
	                                                                                            {u"goal_text"_s, u"Ship cleanly"_s},
	                                                                                            {u"goal_files"_s, QJsonArray{u"docs/spec.md"_s, u"src/main.rs"_s}}},
	                                                                                u"Created session \"worker\" (id ses_b)."_s,
	                                                                                QJsonObject{{u"session_id"_s, u"ses_b"_s}}),
	                                                                   makeToolPart(u"c_resume_goal"_s, u"resume_session"_s,
	                                                                                QJsonObject{{u"session"_s, u"ses_b"_s},
	                                                                                            {u"prompt"_s, u"Continue"_s},
	                                                                                            {u"goal_text"_s, u"Keep tests green"_s}},
	                                                                                u"Resumed session \"worker\" (id ses_b)."_s,
	                                                                                QJsonObject{{u"session_id"_s, u"ses_b"_s}}),
	                                                                   makeToolPart(u"c_create_plain"_s, u"create_session"_s,
	                                                                                QJsonObject{{u"name"_s, u"plain"_s},
	                                                                                            {u"prompt"_s, u"No goal here"_s}},
	                                                                                u"Created session \"plain\" (id ses_c)."_s,
	                                                                                QJsonObject{{u"session_id"_s, u"ses_c"_s}})
	                                                               }}}}}}});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 900);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	auto findToolBlockByCallId = [&](const QString& callId) {
		return findItem(window->contentItem(), [&](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ToolBlock_QMLTYPE")
			       && item->property("callId").toString() == callId;
		});
	};
	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	const auto findAllVisibleByName = [](QQuickItem* root, const QString& name) {
		QList<QQuickItem*> found;
		const auto walk = [&](const auto& self, QQuickItem* item) -> void {
			if(item->objectName() == name && item->isVisible())
			{
				found.append(item);
			}
			for(QQuickItem* child : item->childItems())
			{
				self(self, child);
			}
		};
		walk(walk, root);
		return found;
	};

	QQuickItem* createGoalBlock = nullptr;
	QQuickItem* resumeGoalBlock = nullptr;
	QQuickItem* createPlainBlock = nullptr;
	QTRY_VERIFY([&] {
		createGoalBlock = findToolBlockByCallId(u"c_create_goal"_s);
		resumeGoalBlock = findToolBlockByCallId(u"c_resume_goal"_s);
		createPlainBlock = findToolBlockByCallId(u"c_create_plain"_s);
		return createGoalBlock && resumeGoalBlock && createPlainBlock;
	}());

	QVERIFY(QMetaObject::invokeMethod(createGoalBlock, "toggleExpanded"));
	QVERIFY(QMetaObject::invokeMethod(resumeGoalBlock, "toggleExpanded"));
	QVERIFY(QMetaObject::invokeMethod(createPlainBlock, "toggleExpanded"));
	QTRY_VERIFY(createGoalBlock->property("open").toBool() && !createGoalBlock->property("folding").toBool());
	QTRY_VERIFY(resumeGoalBlock->property("open").toBool() && !resumeGoalBlock->property("folding").toBool());
	QTRY_VERIFY(createPlainBlock->property("open").toBool() && !createPlainBlock->property("folding").toBool());

	QQuickItem* createGoalSection = findByName(createGoalBlock, u"sessionToolGoalSection"_s);
	QQuickItem* createGoalText = findByName(createGoalBlock, u"sessionToolGoalText"_s);
	QQuickItem* createGoalFiles = findByName(createGoalBlock, u"sessionToolGoalFiles"_s);
	QVERIFY(createGoalSection && createGoalText && createGoalFiles);
	QVERIFY(createGoalSection->isVisible());
	QVERIFY(createGoalText->isVisible());
	const QVariantList createGoalSegments = createGoalText->property("segments").toList();
	QCOMPARE(createGoalSegments.size(), 1);
	QCOMPARE(createGoalSegments.at(0).toMap().value(u"kind"_s).toString(), u"markdown"_s);
	QCOMPARE(createGoalSegments.at(0).toMap().value(u"content"_s).toString(), u"Ship cleanly"_s);
	QVERIFY(createGoalFiles->isVisible());
	QCOMPARE(findAllVisibleByName(createGoalFiles, u"sessionToolGoalFileChip"_s).size(), 2);

	QQuickItem* resumeGoalSection = findByName(resumeGoalBlock, u"sessionToolGoalSection"_s);
	QQuickItem* resumeGoalText = findByName(resumeGoalBlock, u"sessionToolGoalText"_s);
	QQuickItem* resumeGoalFiles = findByName(resumeGoalBlock, u"sessionToolGoalFiles"_s);
	QVERIFY(resumeGoalSection && resumeGoalText && resumeGoalFiles);
	QVERIFY(resumeGoalSection->isVisible());
	QVERIFY(resumeGoalText->isVisible());
	const QVariantList resumeGoalSegments = resumeGoalText->property("segments").toList();
	QCOMPARE(resumeGoalSegments.size(), 1);
	QCOMPARE(resumeGoalSegments.at(0).toMap().value(u"kind"_s).toString(), u"markdown"_s);
	QCOMPARE(resumeGoalSegments.at(0).toMap().value(u"content"_s).toString(), u"Keep tests green"_s);
	QVERIFY(!resumeGoalFiles->isVisible());

	QQuickItem* plainGoalSection = findByName(createPlainBlock, u"sessionToolGoalSection"_s);
	QVERIFY(plainGoalSection);
	QVERIFY(!plainGoalSection->isVisible());
	QVERIFY2(warningSpy.isEmpty(), "SessionBody goal section emitted QML warnings");
}

void TestMainWindow::configJsonFormattingPreservesTokens()
{
	TextEditSupport support;
	const auto raw = uR"({"a":[-0,1.00e+03,9007199254740993,18446744073709551616,{},[]],"a":"//,\"\\\u4e2d",})"_s;
	const auto expected = uR"({
  "a": [
    -0,
    1.00e+03,
    9007199254740993,
    18446744073709551616,
    {},
    []
  ],
  "a": "//,\"\\\u4e2d",
})"_s;
	QCOMPARE(support.formatConfigForEditing(raw), expected);
	QString expectedCrlf = expected;
	expectedCrlf.replace(u"\n"_s, u"\r\n"_s);
	expectedCrlf.append(u"\r\n"_s);
	QCOMPARE(support.formatConfigForEditing(raw + u"\r\n"_s), expectedCrlf);
	QCOMPARE(support.formatConfigForEditing(u"\uFEFF"_s + raw), u"\uFEFF"_s + expected);
	QCOMPARE(support.formatConfigForEditing(u"{\n\"a\":1}"_s), u"{\n  \"a\": 1\n}"_s);
	for(const auto& sample : {u"{}"_s, u"{/*x*/\"a\":1}"_s, u"{\"a\":true}//x"_s,
	                          u"{\"a\":}"_s, u"[]"_s, u"{\"a\":1,,}"_s})
	{
		QCOMPARE(support.formatConfigForEditing(sample), sample);
	}
	const auto limit = support.maxHighlightChars();
	QCOMPARE(limit, 200000);
	const auto padded = u"{\"x\":\""_s + QString(limit - 13, u'x') + u"\"}"_s;
	QCOMPARE(support.formatConfigForEditing(padded).size(), limit);
	const auto overLimit = padded.left(padded.size() - 2) + u"x\"}"_s;
	QCOMPARE(support.formatConfigForEditing(overLimit), overLimit);
	const auto manyItems = u"{\"x\":["_s + u"0,"_s.repeated(40000) + u"0]}"_s;
	QCOMPARE(support.formatConfigForEditing(manyItems), manyItems);
	const auto huge = u"{\"x\":\""_s + QString(2 * 1024 * 1024, u'x') + u"\"}"_s;
	QCOMPARE(support.formatConfigForEditing(huge), huge);

	const QString prevCrlf = u"\uFEFF{\r\n  \"a\": 1\r\n}\r\n"_s;
	QCOMPARE(support.mergeConfigEdit(prevCrlf, u"{\n  \"a\": 1\n}\n"_s), prevCrlf);
	QCOMPARE(support.mergeConfigEdit(prevCrlf, u"{\n  \"a\": 2,\n  \"b\": 3\n}\n"_s),
	         u"\uFEFF{\r\n  \"a\": 2,\r\n  \"b\": 3\r\n}\r\n"_s);
}

void TestMainWindow::configJsonHighlightsEditableDocument()
{
	MainFixture f;
	const QString initialRaw = u"{\"n\":42,\"x\":\"sample\"}\r\n"_s;
	f.stub.setConfigRawText(initialRaw);
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};

	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());

	auto* editor = f.workspace->configEditor();
	QVERIFY(editor->setMode(u"json"_s));
	QVERIFY(!findByName(configDialog, u"configJsonPreview"_s));
	QVERIFY(!findByName(configDialog, u"configEditOriginalButton"_s));
	auto* rawEditor = findByName(configDialog, u"configRawJsonEditor"_s);
	QVERIFY(rawEditor);
	QVERIFY(rawEditor->isVisible());
	QVERIFY(!rawEditor->property("readOnly").toBool());
	QCOMPARE(rawEditor->property("text").toString(), u"{\n  \"n\": 42,\n  \"x\": \"sample\"\n}\n"_s);
	QVERIFY(!editor->isDirty());
	QCOMPARE(editor->rawText(), initialRaw);
	const auto colored = [](QQuickItem* item) {
		auto* wrapper = item->property("textDocument").value<QQuickTextDocument*>();
		if(!wrapper || !wrapper->textDocument())
		{
			return false;
		}
		for(auto block = wrapper->textDocument()->firstBlock(); block.isValid(); block = block.next())
		{
			for(const auto& range : block.layout()->formats())
			{
				if(range.format.hasProperty(QTextFormat::ForegroundBrush) && range.format.foreground().color().isValid())
				{
					return true;
				}
			}
		}
		return false;
	};
	QTRY_VERIFY(colored(rawEditor));
	rawEditor->forceActiveFocus();
	QTRY_VERIFY(rawEditor->hasActiveFocus());
	QVERIFY(rawEditor->setProperty("cursorPosition", 2));
	f.workspace->settings()->setTheme(refgui::workspace::Settings::Dark);
	QTRY_VERIFY(colored(rawEditor));
	QCOMPARE(rawEditor->property("cursorPosition").toInt(), 2);
	QVERIFY(!editor->isDirty());
	QCOMPARE(editor->rawText(), initialRaw);
	QTest::keyClick(window, Qt::Key_A);
	QTRY_VERIFY(editor->isDirty());
	QVERIFY(editor->rawText().endsWith(u"\r\n"_s));
	f.workspace->settings()->setTheme(refgui::workspace::Settings::Light);
	QTRY_VERIFY(rawEditor->property("canUndo").toBool());
	QVERIFY(QMetaObject::invokeMethod(rawEditor, "undo"));
	QTRY_VERIFY(!editor->isDirty());
	QCOMPARE(editor->rawText(), initialRaw);
	editor->setRawText(u"{\"a\":\""_s + QString(200001, u'a') + u"\"}"_s);
	QTRY_VERIFY(!colored(rawEditor));
	editor->discard();
	QTRY_VERIFY(colored(rawEditor));
	QVERIFY(!editor->isDirty());
	QCOMPARE(editor->rawText(), initialRaw);
	QVERIFY(warningSpy.isEmpty());
}

void TestMainWindow::configJsonEditingKeepsOriginalAndSubscription()
{
	MainFixture f;
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};

	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());

	auto* editor = f.workspace->configEditor();
	for(bool subscribed : {false, true})
	{
		if(subscribed)
		{
			f.stub.setConfigSubscription(QJsonObject{{u"url"_s, u"https://example.org"_s}});
		}
		for(bool compact : {true, false})
		{
			const QString raw = compact ? u"{\"a\":[1,true]}"_s : u"{\r\n  \"a\": [1,true]\r\n}\r\n"_s;
			f.stub.setConfigRawText(raw);
			editor->loadFile(u"ref.json"_s);
			QTRY_VERIFY(!editor->isLoading());
			QVERIFY(editor->setMode(u"json"_s));
			QVERIFY(!findByName(configDialog, u"configJsonPreview"_s));
			QVERIFY(!findByName(configDialog, u"configEditOriginalButton"_s));
			auto* rawEditor = findByName(configDialog, u"configRawJsonEditor"_s);
			QVERIFY(rawEditor && rawEditor->isVisible() && !rawEditor->property("readOnly").toBool());
			QVERIFY(rawEditor->property("text").toString().contains(u"\n  \"a\": [\n    1,\n    true\n  ]\n"_s));
			QVERIFY(!editor->isDirty());
			QCOMPARE(editor->rawText(), raw);
			QTest::keyClick(window, Qt::Key_S, Qt::ControlModifier);
			QVERIFY(QMetaObject::invokeMethod(configDialog, "triggerSave"));
			QVERIFY(editor->setMode(u"visual"_s));
			QVERIFY(QMetaObject::invokeMethod(configDialog, "triggerSave"));
			QVERIFY(!editor->isBusy());
			QVERIFY(!editor->isDirty());
			QCOMPARE(editor->rawText(), raw);
			QCOMPARE(editor->isSelectedFileSubscribed(), subscribed);
			QCOMPARE(f.stub.saveConfigCalls(), 0);
		}
	}
	// Duplicate keys on a subscribed profile stay visible and editable in JSON mode, blocking save until fixed.
	const QString duplicateRaw = uR"({"a":1,"\u0061":2})"_s;
	f.stub.setConfigRawText(duplicateRaw);
	editor->loadFile(u"ref.json"_s);
	QTRY_VERIFY(!editor->isLoading());
	QCOMPARE(editor->mode(), u"json"_s);
	QVERIFY(!editor->parseError().isEmpty());
	QVERIFY(!editor->isDirty());
	auto* rawEditor = findByName(configDialog, u"configRawJsonEditor"_s);
	auto* parseBanner = findByName(configDialog, u"configParseErrorBanner"_s);
	QVERIFY(rawEditor && rawEditor->isVisible() && !rawEditor->property("readOnly").toBool());
	QVERIFY(parseBanner && parseBanner->isVisible());
	const QString dupShown = rawEditor->property("text").toString();
	QVERIFY(dupShown.contains(u"\"a\": 1"_s) && dupShown.contains(u"\"\\u0061\": 2"_s));
	QVERIFY(!configDialog->property("canSave").toBool());
	QVERIFY(QMetaObject::invokeMethod(configDialog, "triggerSave"));
	QCOMPARE(f.stub.saveConfigCalls(), 0);

	const QString fixedDisplay = u"{\n  \"a\": 1,\n  \"b\": 2\n}"_s;
	QVERIFY(rawEditor->setProperty("text", fixedDisplay));
	QTRY_VERIFY(editor->parseError().isEmpty());
	QTRY_VERIFY(editor->isDirty());
	QTRY_VERIFY(configDialog->property("canSave").toBool());
	QVERIFY(QMetaObject::invokeMethod(configDialog, "triggerSave"));
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QTRY_VERIFY(!editor->isDirty());
	QVERIFY(editor->isSelectedFileSubscribed());
	QCOMPARE(f.stub.savedConfigRawText(), fixedDisplay);
	QVERIFY(warningSpy.isEmpty());
}

void TestMainWindow::configDelayNeverResetsTools()
{
	ConfigWindow f;
	f.stub.configChanges = {configPin(u"tools"_s)};
	f.open(uR"({"tools":{"bash":false},"delay":2})"_s);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "selectCategory", Q_ARG(QVariant, u"permissions"_s)));
	auto* reset = f.item(u"configDelayModeRow_reset"_s);
	QVERIFY(reset && !reset->isVisible());
	f.stub.configChanges.append(configPin(u"delay"_s));
	f.stub.previewText = f.stub.savedConfigRawText();
	f.stub.previewChanges = {configPin(u"tools"_s)};
	f.stub.setConfigRawText(uR"({"tools":{"bash":false},"delay":3})"_s);
	editor->loadFile(u"ref.json"_s);
	QTRY_VERIFY(reset->isVisible());
	QVERIFY(QMetaObject::invokeMethod(reset, "clicked"));
	QTRY_VERIFY(editor->canUndoReset());
	const auto target = f.stub.lastPreview.value(u"target"_s).toObject();
	QCOMPARE(target.value(u"ids"_s).toArray(), QJsonArray{u"pin-delay"_s});
	QVERIFY(target.value(u"draft_paths"_s).toArray().isEmpty());
	QVERIFY(f.item(u"globalDelayField"_s));
	QCOMPARE(f.item(u"globalDelayField"_s)->property("value").toInt(), 2);
	f.dialog->forceActiveFocus();
	QTest::keyClick(f.window, Qt::Key_S, Qt::ControlModifier);
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QTRY_VERIFY(!editor->isBusy());
	QCOMPARE(f.stub.lastSave.value(u"release_ids"_s).toArray(), QJsonArray{u"pin-delay"_s});
	QVERIFY(!editor->boolAt({u"tools"_s, u"bash"_s}, true));
	QCOMPARE(editor->subscriptionChanges().size(), 1);
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configRuleOrderAndPrecision()
{
	ConfigWindow f;
	f.open(uR"({"permission":{"bash":{"foo":"DENY","bar":"ask"},"*":"allow"},"delay":0.1234567})"_s);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "selectCategory", Q_ARG(QVariant, u"permissions"_s)));
	auto* rules = f.item(u"globalPermissionEditor"_s);
	auto* delay = f.item(u"globalDelayField"_s);
	QVERIFY(rules && delay);
	QCOMPARE(rules->property("rules").toList().size(), 3);
	QCOMPARE(rules->property("rules").toList().first().toMap().value(u"action"_s).toString(), u"deny"_s);
	QCOMPARE(delay->property("inputText").toString(), u"0.1234567"_s);
	auto* input = findByTypePrefix(delay, "QQuickTextInput");
	QVERIFY(input);
	QVERIFY(QMetaObject::invokeMethod(input, "editingFinished"));
	QVERIFY(!editor->isDirty());
	for(const auto& text : {u"0.10000000000000001"_s, u"9007199254740993"_s})
	{
		input->setProperty("text", text);
		QVERIFY(QMetaObject::invokeMethod(input, "textEdited"));
		QVERIFY(delay->property("hasValidationError").toBool());
		QVERIFY(!editor->isDirty());
	}
	QVERIFY(QMetaObject::invokeMethod(delay, "resetState"));
	QVERIFY(QMetaObject::invokeMethod(rules, "moveRule", Q_ARG(QVariant, 1), Q_ARG(QVariant, 1)));
	QVERIFY(rules->property("hasValidationError").toBool());
	const QVariantMap patch{{u"action"_s, u"deny"_s}};
	QVERIFY(QMetaObject::invokeMethod(rules, "updateRule", Q_ARG(QVariant, 2), Q_ARG(QVariant, patch)));
	QVERIFY(!f.dialog->property("canSave").toBool());
	QVERIFY(!editor->isDirty());
	QVERIFY(QMetaObject::invokeMethod(rules, "moveRule", Q_ARG(QVariant, 2), Q_ARG(QVariant, -1)));
	QVERIFY(!rules->property("hasValidationError").toBool());
	QCOMPARE(editor->valueAt({u"permission"_s, u"bash"_s, u"foo"_s}).toString(), u"deny"_s);
	QCOMPARE(editor->valueAt({u"permission"_s, u"bash"_s, u"bar"_s}).toString(), u"deny"_s);
	QCOMPARE(editor->keysAt({u"permission"_s}), (QStringList{u"bash"_s, u"*"_s}));
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configFlushBeforeRepeaterRebuild()
{
	ConfigWindow f;
	f.open(uR"({
		"agent":{"A":{}},
		"provider":{"p":{
			"options":{"api_key":"old","base_url":"local"},
			"models":{"m":{"variants":{"v":{}}}}
		}}
	})"_s);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	const auto draft = [&](const QString& name) {
		auto* kv = f.item(name);
		QVERIFY(kv);
		QList<QQuickItem*> inputs;
		findItem(kv, [&](QQuickItem* item) {
			if(QByteArray(item->metaObject()->className()).startsWith("QQuickTextInput"))
			{
				inputs.append(item);
			}
			return false;
		});
		QVERIFY(inputs.size() >= 2);
		inputs.at(inputs.size() - 2)->setProperty("text", u"x"_s);
		inputs.last()->setProperty("text", u"1"_s);
		QVERIFY(QMetaObject::invokeMethod(kv, "updateDraftValidation"));
		QVERIFY(kv->property("hasUncommittedEdit").toBool());
	};
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "selectCategory", Q_ARG(QVariant, u"agents"_s)));
	draft(u"agentOptionsEditor_A"_s);
	QVERIFY(f.item(u"newCustomAgentField"_s));
	QVERIFY(f.item(u"newCustomAgentField"_s)->setProperty("text", u"B"_s));
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "selectCategory", Q_ARG(QVariant, u"providers"_s)));
	QCOMPARE(editor->valueAt({u"agent"_s, u"A"_s, u"options"_s, u"x"_s}).toInt(), 1);
	QVERIFY(editor->contains({u"agent"_s, u"B"_s}));
	auto* api = f.item(u"providerApiKey_p"_s);
	QVERIFY(api && api->setProperty("text", u"synthetic"_s));
	QVERIFY(QMetaObject::invokeMethod(api, "edited"));
	QCOMPARE(editor->valueAt({u"provider"_s, u"p"_s, u"options"_s, u"api_key"_s}).toString(), u"synthetic"_s);
	QVERIFY(!editor->contains({u"provider"_s, u"p"_s, u"options"_s, u"apiKey"_s}));
	draft(u"variantOptionsEditor_p_m_v"_s);
	draft(u"modelOptionsEditor_p_m"_s);
	QVERIFY(f.item(u"newVariantField_p_m"_s) && f.item(u"newModelField_p"_s));
	QVERIFY(f.item(u"newVariantField_p_m"_s)->setProperty("text", u"other"_s));
	QVERIFY(f.item(u"newModelField_p"_s)->setProperty("text", u"second"_s));
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "triggerSave"));
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QTRY_VERIFY(!editor->isBusy());
	const QStringList models{u"provider"_s, u"p"_s, u"models"_s};
	QVERIFY(editor->contains(models + QStringList{u"second"_s}));
	QVERIFY(editor->contains(models + QStringList{u"m"_s, u"variants"_s, u"other"_s}));
	QCOMPARE(editor->valueAt(models + QStringList{u"m"_s, u"options"_s, u"x"_s}).toInt(), 1);
	QCOMPARE(editor->valueAt(models + QStringList{u"m"_s, u"variants"_s, u"v"_s, u"x"_s}).toInt(), 1);
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configResetBranchUndoRedo()
{
	ConfigWindow f;
	f.stub.configChanges = {configPin(u"model"_s)};
	f.open(uR"({"model":"p/a","delay":2})"_s);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	QVERIFY(f.item(u"generalModelRow_reset"_s));
	QVERIFY(QMetaObject::invokeMethod(f.item(u"generalModelRow_reset"_s), "clicked"));
	QTRY_VERIFY(editor->canUndoReset());
	QVERIFY(editor->isDirty()); // Same text, but an ID was released.
	editor->setValueAt({u"delay"_s}, 9);
	auto* undo = f.item(u"configUndoResetButton"_s);
	auto* redo = f.item(u"configRedoResetButton"_s);
	QVERIFY(undo && redo);
	QVERIFY(QMetaObject::invokeMethod(undo, "clicked"));
	QCOMPARE(editor->valueAt({u"delay"_s}).toInt(), 2);
	QVERIFY(editor->isDirty());
	QVERIFY(QMetaObject::invokeMethod(undo, "clicked"));
	QVERIFY(!editor->isDirty());
	QVERIFY(QMetaObject::invokeMethod(redo, "clicked"));
	QVERIFY(editor->isDirty());
	QVERIFY(QMetaObject::invokeMethod(redo, "clicked"));
	QCOMPARE(editor->valueAt({u"delay"_s}).toInt(), 9);
	QVERIFY(QMetaObject::invokeMethod(undo, "clicked"));
	editor->setValueAt({u"delay"_s}, 6);
	QVERIFY(!editor->canRedoReset());
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configSaveExitContinuation_data()
{
	QTest::addColumn<QString>("scenario");
	for(const auto* name : {"pointed", "reset-open", "nested-plain", "nested-action", "normal-close", "saved-first",
	                        "early-busy", "early-saved-action", "early-failed-action"})
		QTest::newRow(name) << QString::fromLatin1(name);
}

void TestMainWindow::configSaveExitContinuation()
{
	QFETCH(QString, scenario);
	using Editor = workspace::ConfigEditorController;
	ConfigWindow f;
	auto* e = f.workspace->configEditor();
	const bool normal = scenario == "normal-close"_L1;
	const bool reset = scenario == "reset-open"_L1;
	const bool reads = scenario == "pointed"_L1 || reset || scenario == "saved-first"_L1;
	const bool action = scenario.endsWith(u"-action"_s);
	const bool viaSaved = scenario == "saved-first"_L1 || scenario == "early-saved-action"_L1;
	const bool viaFailed = scenario == "early-failed-action"_L1;
	const auto file = u"ref.json"_s;
	const auto raw = uR"({"model":"p/a","delay":2})"_s;
	const auto read = u"get_config_files"_s, write = u"save_config_file"_s;
	const auto revision = f.stub.configRevision();
	const auto answer = f.fake.onRequest;
	QList<QJsonObject> held;
	QPointer<QQuickItem> dialog, save;
	const auto current = [&] {
		return findItem(f.window->contentItem(), [](auto* item) { return item->objectName() == "configDialog"_L1; });
	};
	const auto continuation = [&] {
		return dialog ? f.engine.newQObject(dialog.data()).property(u"continueAfterSave"_s) : QJSValue();
	};
	const auto pending = [&] { return continuation().isObject(); };
	int exits = 0, takeovers = 0, closed = 0;
	bool armed = false, started = false, installed = false, clicked = false, hadAction = false;
	quint64 version = 0;
	QString trace;
	QObject observer;
	QMetaObject::Connection exit, terminal;
	connect(f.workspace.get(), &Workspace::dialogChanged, &observer, [&] {
		if(f.workspace->dialog().isEmpty())
			++closed;
	});
	connect(e, &Editor::busyStateChanged, &observer, [&] {
		if(armed)
			trace += e->isSaving() ? u'S' : e->isLoading() ? u'L' : u'-';
	});
	connect(e, &Editor::saved, &observer, [&] { trace += u'+'; });
	connect(e, &Editor::saveFailed, &observer, [&] { trace += u'!'; });
	connect(e, &Editor::toastRequested, &observer, [&](const QString& level) { trace += level == "info"_L1 ? u'i' : u'?'; });

	const auto takeover = [&] {
		++takeovers;
		if(reads)
		{
			if(reset)
			{
				e->reset();
				e->open();
			}
			else
				e->loadFile(file);
			return;
		}
		if(!viaFailed)
			e->setValueAt({u"delay"_s}, 8);
		if(!action)
		{
			e->save();
			return;
		}
		const QVariant next = QVariantMap{{u"type"_s, u"new"_s}};
		clicked = dialog && QMetaObject::invokeMethod(dialog.data(), "guardOrRun", Q_ARG(QVariant, next))
			&& save && save->isVisible() && save->isEnabled() && QMetaObject::invokeMethod(save.data(), "clicked");
		hadAction = pending();
	};
	const auto onBusy = [&] {
		if(!armed)
			return;
		if(e->isSaving())
		{
			started = true;
			return;
		}
		if(!started)
			return;
		disconnect(exit);
		++exits;
		installed = trace == "S-"_L1 && !e->isBusy() && !e->isLoading() && e->canEdit() && !e->isDirty()
			&& e->errorText().isEmpty() && e->draftSerial() == version + 1 && !e->canUndoReset() && !e->canRedoReset()
			&& e->subscriptionChanges().isEmpty() && e->rawText() == raw && e->selectedFile() == file;
		if(viaFailed)
			e->setValueAt({u"delay"_s}, 8);
		else if(!normal && !viaSaved)
			takeover();
	};
	const auto cleanup = qScopeGuard([&] {
		disconnect(e, nullptr, &observer, nullptr);
		disconnect(f.workspace.get(), nullptr, &observer, nullptr);
		f.fake.onRequest = answer;
	});
	// Install these before even creating Main.qml. The old signal must neither
	// authorize a close after the takeover nor retire a newly created listener.
	if(viaSaved || viaFailed)
	{
		terminal = connect(e, viaSaved ? &Editor::saved : &Editor::saveFailed, &observer, [&] {
			disconnect(terminal);
			takeover();
		});
	}
	if(scenario == "early-busy"_L1)
		exit = connect(e, &Editor::busyStateChanged, &observer, onBusy);
	f.stub.configChanges = {configPin(u"model"_s)};
	f.open(raw);
	QVERIFY(!QTest::currentTestFailed() && f.dialog);
	dialog = f.dialog;
	QVERIFY(continuation().isNull());
	QSignalSpy creating(dialog.data(), SIGNAL(creatingNewChanged()));
	QVERIFY(creating.isValid());
	const auto base = f.fake.requests().size();
	const auto packets = [&] {
		QList<QJsonObject> result;
		for(const auto& r : f.fake.requests().mid(base))
		{
			const auto op = r.value(u"op"_s).toString();
			if(op == read || op == write || op == "preview_config_reset"_L1)
				result.append(r);
		}
		return result;
	};
	auto* button = f.item(u"generalModelRow_reset"_s);
	QVERIFY(button && QMetaObject::invokeMethod(button, "clicked"));
	QTRY_VERIFY(e->canUndoReset() && e->isDirty() && !e->isBusy());
	QVERIFY(e->rawText() == raw && e->canEdit());
	QCOMPARE(packets().size(), 1);
	QVERIFY(packets().first().value(u"op"_s).toString() == "preview_config_reset"_L1);
	QVERIFY(QMetaObject::invokeMethod(dialog.data(), "requestClose"));
	save = f.item(u"configDirtySaveButton"_s);
	QTRY_VERIFY(f.dirtySaveExposed(save));
	f.fake.onRequest = [&](const QJsonObject& request) {
		const auto op = request.value(u"op"_s).toString();
		if(op == read || op == write)
			held.append(request);
		else
			answer(request);
	};
	if(scenario != "early-busy"_L1)
		exit = connect(e, &Editor::busyStateChanged, &observer, onBusy);
	version = e->draftSerial();
	armed = true;
	QTest::mouseClick(f.window, Qt::LeftButton, Qt::NoModifier, save->mapToScene(save->boundingRect().center()).toPoint());
	QTRY_COMPARE(held.size(), 1);
	QVERIFY(dialog && pending() && e->isSaving() && !e->isLoading() && !closed);
	QCOMPARE(trace, u"S"_s);
	const auto first = held.takeFirst();
	QCOMPARE(packets().size(), 2);
	QVERIFY(packets().last() == first && first.contains(u"id"_s) && first.value(u"op"_s) == write);
	QVERIFY(first.value(u"file"_s) == file && first.value(u"content"_s) == raw);
	QVERIFY(first.value(u"expected_revision"_s) == revision && first.value(u"release_ids"_s).toArray() == QJsonArray{u"pin-model"_s});
	answer(first);
	QTRY_COMPARE(exits, 1);
	QVERIFY(installed);
	const auto nextRevision = f.stub.configRevision();
	QVERIFY(nextRevision != revision);
	QCOMPARE(takeovers, int(!normal));
	if(normal)
	{
		QTRY_VERIFY(!dialog && !current());
		QCOMPARE(closed, 1);
		QVERIFY(f.workspace->dialog().isEmpty());
		QCOMPARE(trace, u"S-+"_s);
		QCOMPARE(packets().size(), 2);
		QVERIFY(creating.isEmpty() && f.warnings.isEmpty());
		return;
	}

	QString expected = viaSaved ? u"S-+"_s : viaFailed ? u"S-!"_s : u"S-"_s;
	QJsonValue lastId = first.value(u"id"_s);
	bool cleared = false;
	if(reads)
	{
		QTRY_COMPARE(held.size(), 1);
		const auto get = held.takeFirst();
		QVERIFY(get.value(u"op"_s) == read && get.contains(u"file"_s) == !reset);
		QVERIFY(reset || get.value(u"file"_s) == file);
		QVERIFY(get.contains(u"id"_s) && get.value(u"id"_s) != lastId);
		lastId = get.value(u"id"_s);
		QVERIFY(e->isLoading() && !e->isSaving());
		QSignalSpy files(e, &Editor::filesChanged);
		answer(get);
		QTRY_COMPARE(files.size(), 1);
		QVERIFY(e->canEdit() && !e->isBusy() && !e->isDirty() && e->rawText() == raw && e->selectedFile() == file);
		expected += u"L-"_s;
		cleared = continuation().isNull();
		QVERIFY(dialog && dialog == current() && !closed);
		e->setValueAt({u"delay"_s}, 8);
		QVERIFY(QMetaObject::invokeMethod(dialog.data(), "triggerSave"));
	}
	else
		cleared = continuation().isNull();
	QVERIFY(e->isSaving() && !e->isLoading() && e->isDirty());
	QTRY_COMPARE(held.size(), 1);
	const bool pendingAfterReturn = pending();
	const auto second = held.takeFirst();
	QVERIFY(second.contains(u"id"_s) && second.value(u"id"_s) != lastId && second.value(u"id"_s) != first.value(u"id"_s));
	QVERIFY(second.value(u"op"_s) == write && second.value(u"file"_s) == file);
	QVERIFY(second.value(u"expected_revision"_s) == nextRevision && !second.contains(u"release_ids"_s));
	QVERIFY(second.value(u"content"_s) == e->rawText() && e->valueAt({u"delay"_s}).toInt() == 8);
	QCOMPARE(trace, expected + u'S');
	QVERIFY(creating.isEmpty() && !closed);
	f.stub.savedChanges = QJsonArray{configPin(u"delay"_s)};
	answer(second);
	QTRY_VERIFY(!e->isBusy());
	QCOMPARE(packets().size(), 3 + int(reads));
	QVERIFY(packets().last() == second);
	QVERIFY(e->canEdit() && !e->isDirty() && e->valueAt({u"delay"_s}).toInt() == 8);
	QCOMPARE(trace.count(u'+'), 1 + int(viaSaved));
	QCOMPARE(trace.count(u'!'), int(viaFailed));
	QCOMPARE(closed, 0);
	QVERIFY(dialog && dialog == current() && f.workspace->dialog() == "config"_L1);
	QVERIFY(action ? clicked && hadAction && pendingAfterReturn : cleared && !pendingAfterReturn);
	QCOMPARE(trace, expected + u"S-+i"_s);
	QVERIFY(continuation().isNull());
	QCOMPARE(creating.size(), int(action));
	QCOMPARE(dialog->property("creatingNew").toBool(), action);
	QVERIFY(f.warnings.isEmpty());

	if(action)
	{
		// A new window on the same controller must not inherit any listener.
		f.fake.onRequest = answer;
		QVERIFY(QMetaObject::invokeMethod(dialog.data(), "requestClose"));
		QTRY_VERIFY(!dialog && !current());
		f.workspace->commands()->run(u"config"_s);
		QTRY_VERIFY((dialog = current()) && !e->isBusy() && e->canEdit());
		QVERIFY(continuation().isNull());
		e->setValueAt({u"delay"_s}, 9);
		QVERIFY(QMetaObject::invokeMethod(dialog.data(), "triggerSave"));
		QTRY_COMPARE(trace.count(u'+'), 2 + int(viaSaved));
		QCOMPARE(closed, 1);
		QCOMPARE(packets().size(), 5);
		QVERIFY(dialog && dialog == current() && !dialog->property("creatingNew").toBool());
		QVERIFY(!e->isBusy() && !e->isDirty() && f.warnings.isEmpty());
	}
}

void TestMainWindow::configSaveInstallTail_data()
{
	QTest::addColumn<QString>("scenario");
	for(const auto* name : {"get-tail", "activate-tail", "install-edit", "exit-point", "saved-history"})
		QTest::newRow(name) << QString::fromLatin1(name);
}

void TestMainWindow::configSaveInstallTail()
{
	QFETCH(QString, scenario);
	using Editor = workspace::ConfigEditorController;
	ConfigWindow f;
	auto* e = f.workspace->configEditor();
	const bool get = scenario == "get-tail"_L1, activate = scenario == "activate-tail"_L1;
	const bool tail = get || activate, edit = scenario == "install-edit"_L1;
	const bool point = scenario == "exit-point"_L1, history = scenario == "saved-history"_L1;
	const auto file = u"ref.json"_s, raw = uR"({"model":"p/a","delay":2})"_s;
	const auto read = u"get_config_files"_s, select = u"select_config_file"_s;
	const auto write = u"save_config_file"_s, preview = u"preview_config_reset"_s;
	const auto answer = f.fake.onRequest;
	QList<QJsonObject> held, expected;
	QPointer<QQuickItem> dialog, save;
	const auto original = [&] {
		return dialog && f.workspace->dialog() == "config"_L1 && dialog == findItem(f.window->contentItem(), [](auto* item) {
			return item->objectName() == "configDialog"_L1;
		});
	};
	const auto action = [&] {
		return dialog ? f.engine.newQObject(dialog.data()).property(u"continueAfterSave"_s) : QJSValue();
	};
	const auto pending = [&] {
		return dialog ? f.engine.newQObject(dialog.data()).property(u"pendingDirtyAction"_s) : QJSValue();
	};
	const auto isAction = [](const QJSValue& value, const QString& type) {
		return value.isObject() && value.property(u"type"_s).toString() == type;
	};
	const auto ready = [&] {
		return e->selectedFile() == file && e->isSelectedFileActive() && e->isSelectedFileSubscribed() && e->canEdit()
			&& e->editStatus() == "ready"_L1 && e->mode() == "visual"_L1 && e->errorText().isEmpty() && e->parseError().isEmpty();
	};
	const auto clean = [&] {
		return ready() && !e->isDirty() && !e->canUndoReset() && !e->canRedoReset();
	};
	const auto saving = [&] { return e->isSaving() && !e->isLoading() && e->resetReview().isEmpty(); };
	const auto delay = [&] { return e->valueAt({u"delay"_s}).toInt(); };
	QString trace, sent;
	int closed = 0, launch = 0, beforeRead = 0;
	quint64 draft = 0, readDraft = 0;
	bool started = false, readStarted = false, readInstalled = false, clicked = false;
	bool edited = false, clearedHistory = false;
	struct Publication
	{
		int revision;
		quint64 version;
		bool saving, dirty, clean, hasNew, cleared, creating;
	};
	QList<Publication> files, env;
	const auto snapshot = [&] {
		return Publication{e->revision(), e->draftSerial(), saving(), e->isDirty(), clean(), isAction(action(), u"new"_s),
		                   action().isNull(), dialog && dialog->property("creatingNew").toBool()};
	};
	QObject observer;
	QMetaObject::Connection exit, install, terminal;
	const auto cleanup = qScopeGuard([&] {
		disconnect(e, nullptr, &observer, nullptr);
		disconnect(f.workspace.get(), nullptr, &observer, nullptr);
		f.fake.onRequest = answer;
	});
	// This control must see the installed action before the QML saved listener.
	if(history)
	{
		terminal = connect(e, &Editor::saved, &observer, [&] {
			disconnect(terminal);
			if(!original() || !clean() || e->isBusy() || e->rawText() != sent || e->revision() != launch + 1
			   || e->draftSerial() != draft + 1 || !isAction(action(), u"new"_s))
				return;
			e->clearResetHistory();
			clearedHistory = action().isNull() && clean() && e->rawText() == sent && e->revision() == launch + 1
				&& e->draftSerial() == draft + 2;
		}, Qt::DirectConnection);
	}
	if(get)
		f.stub.configChanges = {configPin(u"model"_s)};
	f.open(raw);
	QVERIFY(!QTest::currentTestFailed() && f.dialog);
	dialog = f.dialog;
	QVERIFY(original() && clean() && !e->isBusy() && e->rawText() == raw && e->subscriptionChanges().size() == int(get));
	QVERIFY(action().isNull() && pending().isNull());
	save = f.item(u"configDirtySaveButton"_s);
	QVERIFY(save);
	QSignalSpy creating(dialog.data(), SIGNAL(creatingNewChanged()));
	QVERIFY(creating.isValid());
	connect(f.workspace.get(), &Workspace::dialogChanged, &observer, [&] {
		if(f.workspace->dialog().isEmpty())
			++closed;
	}, Qt::DirectConnection);
	connect(e, &Editor::busyStateChanged, &observer, [&] {
		trace += e->isSaving() ? (e->isLoading() ? u'X' : u'S') : e->isLoading() ? u'L' : u'-';
	}, Qt::DirectConnection);
	connect(e, &Editor::filesChanged, &observer, [&] { trace += u'F'; files.append(snapshot()); }, Qt::DirectConnection);
	connect(e, &Editor::envStatusChanged, &observer, [&] { trace += u'E'; env.append(snapshot()); }, Qt::DirectConnection);
	connect(e, &Editor::saved, &observer, [&] { trace += u'+'; }, Qt::DirectConnection);
	connect(e, &Editor::saveFailed, &observer, [&] { trace += u'!'; }, Qt::DirectConnection);
	connect(e, &Editor::toastRequested, &observer, [&](const QString& level) { trace += level == "info"_L1 ? u'i' : u'?'; }, Qt::DirectConnection);

	const auto base = f.fake.requests().size();
	const auto packets = [&] {
		QList<QJsonObject> result;
		for(const auto& r : f.fake.requests().mid(base))
		{
			const auto op = r.value(u"op"_s).toString();
			if(op == preview || op == read || op == select || op == write)
				result.append(r);
		}
		return result;
	};
	const auto receive = [&](const QString& op) {
		if(held.size() != 1)
			return false;
		const auto& r = held.first();
		if(!r.contains(u"id"_s) || r.value(u"op"_s) != op || r.value(u"file"_s) != file)
			return false;
		for(const auto& previous : std::as_const(expected))
			if(r.value(u"id"_s) == previous.value(u"id"_s))
				return false;
		expected.append(r);
		return packets() == expected;
	};
	f.fake.onRequest = [&](const QJsonObject& r) {
		const auto op = r.value(u"op"_s).toString();
		if(op == read || op == select || op == write)
			held.append(r);
		else
			answer(r);
	};
	// Get-tail takes over A; exit-point takes over B. Observe the rising edge too.
	if(get || point)
	{
		exit = connect(e, &Editor::busyStateChanged, &observer, [&] {
			if(e->isSaving())
			{
				started = true;
				return;
			}
			if(!started)
				return;
			disconnect(exit);
			beforeRead = e->revision();
			readDraft = e->draftSerial();
			if(trace != "SFE-"_L1 || !clean() || e->isBusy() || beforeRead != launch + 1 || readDraft != draft + 1
			   || e->rawText() != sent || (get && !e->subscriptionChanges().isEmpty()))
				return;
			e->loadFile(file);
			readStarted = e->isLoading() && !e->isSaving();
		}, Qt::DirectConnection);
	}
	if(get)
	{
		const auto revision = f.stub.configRevision();
		auto* button = f.item(u"generalModelRow_reset"_s);
		QVERIFY(button && QMetaObject::invokeMethod(button, "clicked"));
		QTRY_VERIFY(e->canUndoReset() && e->isDirty() && !e->isBusy());
		QVERIFY(ready() && e->rawText() == raw && trace == "L-"_L1);
		trace.clear();
		expected = packets();
		QCOMPARE(expected.size(), 1);
		const auto p = expected.first();
		QVERIFY(p.contains(u"id"_s) && p.value(u"op"_s) == preview && p.value(u"file"_s) == file && p.value(u"content"_s) == raw);
		QVERIFY(p.value(u"expected_revision"_s) == revision && p.value(u"release_ids"_s).isArray() && p.value(u"release_ids"_s).toArray().isEmpty());
		QVERIFY(p.value(u"target"_s).toObject().value(u"ids"_s).toArray() == QJsonArray{u"pin-model"_s});
		QVERIFY(QMetaObject::invokeMethod(dialog.data(), "requestClose") && isAction(pending(), u"close"_s));
		QTRY_VERIFY(f.dirtySaveExposed(save));
		launch = e->revision();
		draft = e->draftSerial();
		sent = raw;
		QTest::mouseClick(f.window, Qt::LeftButton, Qt::NoModifier, save->mapToScene(save->boundingRect().center()).toPoint());
		QTRY_VERIFY(!held.isEmpty());
		QVERIFY(receive(write) && saving() && isAction(action(), u"close"_s) && pending().isNull());
		const auto a = held.takeFirst();
		QVERIFY(a.value(u"content"_s) == raw && a.value(u"expected_revision"_s) == revision);
		QVERIFY(a.value(u"release_ids"_s).toArray() == QJsonArray{u"pin-model"_s});
		answer(a);
		QTRY_VERIFY(!e->isSaving());
		QVERIFY(readStarted && f.stub.configRevision() != revision);
	}
	const auto startB = [&] {
		e->setValueAt({u"delay"_s}, 8);
		launch = e->revision();
		draft = e->draftSerial();
		sent = e->rawText();
		const QVariant next = QVariantMap{{u"type"_s, u"new"_s}};
		clicked = original() && ready() && e->isDirty() && delay() == 8 && dialog->property("canSave").toBool()
			&& QMetaObject::invokeMethod(dialog.data(), "guardOrRun", Q_ARG(QVariant, next)) && isAction(pending(), u"new"_s)
			&& save && save->isVisible() && save->isEnabled() && QMetaObject::invokeMethod(save.data(), "clicked")
			&& isAction(action(), u"new"_s) && pending().isNull() && saving();
	};
	if(activate)
	{
		beforeRead = e->revision();
		readDraft = e->draftSerial();
		e->activateProfile(file);
	}
	if(tail)
	{
		QTRY_VERIFY(!held.isEmpty());
		QVERIFY(receive(get ? read : select) && original() && action().isNull() && !closed && creating.isEmpty());
		QVERIFY(get ? (trace == "SFE-L"_L1 && e->isLoading() && !e->isSaving()) : (trace == "S"_L1 && saving()));
		QCOMPARE(files.size(), int(get));
		install = connect(e, &Editor::draftEditsChanged, &observer, [&, startB] {
			disconnect(install);
			readInstalled = clean() && !e->isBusy() && e->rawText() == raw && e->revision() == beforeRead + 1
				&& e->draftSerial() == readDraft + 1 && files.size() == int(get) && action().isNull();
			if(readInstalled)
				startB();
		}, Qt::DirectConnection);
		answer(held.takeFirst());
		QTRY_VERIFY(env.size() > int(get));
		QVERIFY(readInstalled && launch == beforeRead + 2 && draft == readDraft + 2);
	}
	else
		startB();
	QVERIFY(clicked);
	QTRY_VERIFY(!held.isEmpty());
	QVERIFY(receive(write) && saving() && e->isDirty() && original() && !closed && creating.isEmpty());
	const auto b = held.takeFirst();
	const auto token = f.stub.configRevision();
	QVERIFY(b.value(u"expected_revision"_s) == token && !b.contains(u"release_ids"_s) && b.value(u"content"_s) == sent);
	QVERIFY(e->rawText() == sent && delay() == 8 && e->parsed().size() == 2 && e->valueAt({u"model"_s}).toString() == "p/a"_L1);
	const QString prefix = get ? u"SFE-L-SFE"_s : activate ? u"S-SFEi"_s : u"S"_s;
	QCOMPARE(trace, prefix);
	// Freeze the first difference after all G files receivers, but settle B even on the old tree.
	const bool retained = isAction(action(), u"new"_s);
	const auto index = files.size();
	if(edit)
	{
		install = connect(e, &Editor::draftEditsChanged, &observer, [&] {
			disconnect(install);
			if(!saving() || !clean() || e->rawText() != sent || e->revision() != launch + 1 || e->draftSerial() != draft + 1
			   || !isAction(action(), u"new"_s))
				return;
			e->setValueAt({u"delay"_s}, 9);
			edited = saving() && e->isDirty() && delay() == 9 && isAction(action(), u"new"_s);
		}, Qt::DirectConnection);
	}
	f.stub.savedChanges = QJsonArray{configPin(u"delay"_s)};
	answer(b);
	QTRY_VERIFY(!e->isSaving());
	QVERIFY(f.stub.configRevision() != token && f.stub.savedConfigRawText() == sent);
	if(point)
	{
		QVERIFY(readStarted);
		QTRY_VERIFY(!held.isEmpty());
		QVERIFY(receive(read) && e->isLoading() && !e->isSaving() && trace == "SFE-L"_L1);
		const bool revoked = action().isNull() && creating.isEmpty();
		answer(held.takeFirst());
		QTRY_VERIFY(!e->isBusy());
		QVERIFY(revoked && e->revision() == beforeRead + 1 && e->draftSerial() == readDraft + 1);
	}
	QVERIFY(original() && !closed && ready() && !e->isBusy() && action().isNull() && pending().isNull());
	QCOMPARE(index, int(get) + int(tail));
	QCOMPARE(files.size(), index + 1 + int(point));
	QCOMPARE(env.size(), files.size());
	const auto& installed = files.at(index);
	QVERIFY(installed.saving && installed.dirty == edit && installed.clean == !edit);
	QVERIFY(installed.revision == launch + 1 + int(edit) && installed.version == draft + 1 + quint64(edit));
	if(tail)
	{
		const auto& old = files.at(index - 1);
		QVERIFY(old.saving && old.dirty && old.revision == launch && old.version == draft);
		QCOMPARE(trace, prefix + u"FE-+i"_s);
		QVERIFY(env.at(index - 1).hasNew);
		QVERIFY(env.at(index).hasNew && !env.at(index).creating && env.at(index).saving);
	}
	QVERIFY(retained);
	QCOMPARE(creating.size(), int(tail));
	QCOMPARE(dialog->property("creatingNew").toBool(), tail);
	if(edit)
	{
		QCOMPARE(trace, u"SFE!-"_s);
		QVERIFY(edited && env.at(index).cleared && env.at(index).saving && e->isDirty() && delay() == 9);
		e->discard();
	}
	if(history)
		QVERIFY(clearedHistory && trace == "SFE-+"_L1);
	if(point)
		QCOMPARE(trace, u"SFE-L-FE"_s);
	QVERIFY(clean() && e->rawText() == sent && delay() == 8);
	QVERIFY(packets() == expected && held.isEmpty() && f.warnings.isEmpty());
}

void TestMainWindow::configSaveVisualContinuation_data()
{
	QTest::addColumn<QString>("scenario");
	for(const auto* name : {"clear-name", "exit-name", "clean-close"})
		QTest::newRow(name) << QString::fromLatin1(name);
}

void TestMainWindow::configSaveVisualContinuation()
{
	QFETCH(QString, scenario);
	using Editor = workspace::ConfigEditorController;
	const bool onExit = scenario == "exit-name"_L1, close = scenario == "clean-close"_L1;
	const auto file = u"ref.json"_s, raw = uR"({"delay":2})"_s, name = u"reviewer"_s;
	ConfigWindow f;
	auto* e = f.workspace->configEditor();
	f.open(raw);
	QVERIFY(!QTest::currentTestFailed() && f.dialog);
	QPointer<QQuickItem> dialog = f.dialog;
	const auto current = [&] {
		return findItem(f.window->contentItem(), [](auto* item) { return item->objectName() == "configDialog"_L1; });
	};
	const auto original = [&] { return dialog && dialog == current() && f.workspace->dialog() == "config"_L1; };
	const auto ready = [&] {
		return e->selectedFile() == file && e->isSelectedFileSubscribed() && e->canEdit() && e->editStatus() == "ready"_L1
			&& e->mode() == "visual"_L1 && e->errorText().isEmpty() && e->parseError().isEmpty();
	};
	QVERIFY(original() && ready() && !e->isDirty() && !e->isBusy() && e->rawText() == raw && e->subscriptionChanges().isEmpty());
	const auto base = f.fake.requests().size();
	const auto token = f.stub.configRevision();
	const auto answer = f.fake.onRequest;
	const auto write = u"save_config_file"_s;
	const auto packets = [&] {
		QList<QJsonObject> result;
		for(const auto& r : f.fake.requests().mid(base))
		{
			const auto op = r.value(u"op"_s).toString();
			if(op == write || op == "preview_config_reset"_L1 || op == "get_config_files"_L1 || op == "select_config_file"_L1)
				result.append(r);
		}
		return result;
	};
	const auto action = [&] {
		return dialog ? f.engine.newQObject(dialog.data()).property(u"continueAfterSave"_s) : QJSValue();
	};
	const auto pending = [&] {
		return dialog ? f.engine.newQObject(dialog.data()).property(u"pendingDirtyAction"_s) : QJSValue();
	};
	const auto isClose = [](const QJSValue& value) {
		return value.isObject() && value.property(u"type"_s).toString() == "close"_L1;
	};
	QVERIFY(action().isNull() && pending().isNull());
	QSignalSpy creating(dialog.data(), SIGNAL(creatingNewChanged()));
	QVERIFY(creating.isValid());
	QVERIFY(QMetaObject::invokeMethod(dialog.data(), "selectCategory", Q_ARG(QVariant, u"agents"_s)));
	QPointer<QQuickItem> section, field;
	QTRY_VERIFY(original() && (section = f.item(u"configAgentsSection"_s)) && (field = f.item(u"newCustomAgentField"_s)));
	const auto visual = [&](bool filled) {
		return original() && field && section && field == f.item(u"newCustomAgentField"_s) && section == f.item(u"configAgentsSection"_s)
			&& field->property("text").toString() == (filled ? name : QString()) && section->property("hasPendingChanges").toBool() == filled
			&& dialog->property("sectionHasPending").toBool() == filled && !dialog->property("sectionHasError").toBool()
			&& !e->contains({u"agent"_s, name});
	};
	QVERIFY(visual(false) && !dialog->property("effectiveDirty").toBool());
	e->setValueAt({u"delay"_s}, 8);
	QVERIFY(e->isDirty() && e->parsed().size() == 1 && e->valueAt({u"delay"_s}).toInt() == 8 && dialog->property("canSave").toBool());
	const auto sent = e->rawText();
	const auto launch = e->revision();
	const auto draft = e->draftSerial();
	const auto clean = [&] {
		return ready() && !e->isDirty() && e->rawText() == sent && e->revision() == launch + 1 && e->draftSerial() == draft + 1
			&& !e->canUndoReset() && !e->canRedoReset();
	};
	QList<QJsonObject> held;
	QString trace;
	int closed = 0, hits = 0;
	bool installed = false, before = false, after = false;
	QObject observer;
	QSignalMapper mapper;
	QMetaObject::Connection mapped, hook;
	const auto observe = [&] {
		disconnect(hook);
		if(mapped)
			disconnect(mapped);
		++hits;
		const bool atHook = onExit ? isClose(action()) && trace == "SFE-"_L1
		                           : action().isNull() && (trace == "SFE-"_L1 || trace == "SFE-+"_L1);
		before = atHook && installed && !closed && clean() && !e->isBusy() && visual(false) && pending().isNull()
			&& !dialog->property("effectiveDirty").toBool();
		if(!before || close)
			return;
		// Do not accept, add or leave the section. Only the window should be dirty.
		after = field->setProperty("text", name) && visual(true) && dialog->property("effectiveDirty").toBool()
			&& pending().isNull() && clean() && !e->isBusy();
	};
	const auto cleanup = qScopeGuard([&] {
		disconnect(hook);
		disconnect(mapped);
		disconnect(e, nullptr, &observer, nullptr);
		disconnect(f.workspace.get(), nullptr, &observer, nullptr);
		f.fake.onRequest = answer;
	});
	connect(f.workspace.get(), &Workspace::dialogChanged, &observer, [&] {
		if(f.workspace->dialog().isEmpty())
			++closed;
	}, Qt::DirectConnection);
	connect(e, &Editor::busyStateChanged, &observer, [&] {
		trace += e->isSaving() ? (e->isLoading() ? u'X' : u'S') : e->isLoading() ? u'L' : u'-';
	}, Qt::DirectConnection);
	connect(e, &Editor::filesChanged, &observer, [&] {
		trace += u'F';
		installed = e->isSaving() && !e->isLoading() && clean() && isClose(action()) && f.stub.configRevision() != token;
	}, Qt::DirectConnection);
	connect(e, &Editor::envStatusChanged, &observer, [&] { trace += u'E'; }, Qt::DirectConnection);
	connect(e, &Editor::saved, &observer, [&] { trace += u'+'; }, Qt::DirectConnection);
	connect(e, &Editor::saveFailed, &observer, [&] { trace += u'!'; }, Qt::DirectConnection);
	connect(e, &Editor::toastRequested, &observer, [&](const QString& level) { trace += level == "info"_L1 ? u'i' : u'?'; }, Qt::DirectConnection);
	f.fake.onRequest = [&](const QJsonObject& r) {
		if(r.value(u"op"_s) == write)
			held.append(r);
		else
			answer(r);
	};
	QVERIFY(QMetaObject::invokeMethod(dialog.data(), "requestClose") && isClose(pending()));
	QPointer<QQuickItem> save = f.item(u"configDirtySaveButton"_s);
	QTRY_VERIFY(f.dirtySaveExposed(save));
	QTest::mouseClick(f.window, Qt::LeftButton, Qt::NoModifier, save->mapToScene(save->boundingRect().center()).toPoint());
	QTRY_COMPARE(held.size(), 1);
	QVERIFY(visual(false) && isClose(action()) && pending().isNull() && !closed && creating.isEmpty());
	QVERIFY(trace == "S"_L1 && e->isSaving() && !e->isLoading() && e->isDirty() && packets() == held);
	QVERIFY(e->revision() == launch && e->draftSerial() == draft && e->rawText() == sent);
	const auto a = held.takeFirst();
	QVERIFY(a.contains(u"id"_s) && a.value(u"op"_s) == write && a.value(u"file"_s) == file && a.value(u"content"_s) == sent);
	QVERIFY(a.value(u"expected_revision"_s) == token && !a.contains(u"release_ids"_s));
	if(onExit)
	{
		hook = connect(e, &Editor::busyStateChanged, &observer, [&] {
			if(!e->isSaving())
				observe();
		}, Qt::DirectConnection);
	}
	else
	{
		mapper.setMapping(dialog.data(), 1);
		mapped = connect(dialog.data(), SIGNAL(continueAfterSaveChanged()), &mapper, SLOT(map()), Qt::DirectConnection);
		QVERIFY(mapped);
		hook = connect(&mapper, &QSignalMapper::mappedInt, &observer, [&](int index) {
			if(index == 1)
				observe();
		}, Qt::DirectConnection);
	}
	QVERIFY(hook);
	f.stub.savedChanges = QJsonArray{configPin(u"delay"_s)};
	answer(a);
	QTRY_VERIFY(!e->isBusy());
	QVERIFY(hits == 1 && before && (close || after));
	QVERIFY(trace.count(u'+') == 1 && !trace.contains(u'!') && ready() && !e->isDirty() && f.stub.savedConfigRawText() == sent);
	if(close)
	{
		QCOMPARE(closed, 1);
		QTRY_VERIFY(!dialog && !current());
		QVERIFY(f.workspace->dialog().isEmpty() && trace == "SFE-+"_L1);
	}
	else
	{
		QCOMPARE(closed, 0);
		QVERIFY(original() && clean() && action().isNull() && pending().isNull() && trace == "SFE-+i"_L1);
		QVERIFY(visual(true) && dialog->property("effectiveDirty").toBool());
		QVERIFY(QMetaObject::invokeMethod(dialog.data(), "requestClose"));
		QVERIFY(isClose(pending()) && action().isNull() && visual(true) && save && save->isVisible() && save->isEnabled());
		QVERIFY(!closed && clean() && !e->isBusy() && trace == "SFE-+i"_L1);
	}
	QVERIFY(creating.isEmpty() && held.isEmpty() && packets() == QList<QJsonObject>{a} && f.warnings.isEmpty());
}

void TestMainWindow::configUnsentSaveCancelsContinuation()
{
	ConfigWindow f;
	f.stub.configChanges = {configPin(u"model"_s)};
	const auto original = uR"({"model":"p/a","delay":2})"_s;
	f.open(original);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	QSignalSpy failed(editor, &workspace::ConfigEditorController::saveFailed);
	QSignalSpy saved(editor, &workspace::ConfigEditorController::saved);
	auto* reset = f.item(u"generalModelRow_reset"_s);
	QVERIFY(reset && QMetaObject::invokeMethod(reset, "clicked"));
	QTRY_VERIFY(editor->canUndoReset() && editor->isDirty() && !editor->isBusy());
	QCOMPARE(editor->rawText(), original);
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "requestClose"));
	auto* save = f.item(u"configDirtySaveButton"_s);
	QVERIFY(save && save->isVisible() && save->isEnabled());
	QTRY_VERIFY(f.dirtySaveExposed(save));
	int calls = 0;
	connect(editor, &workspace::ConfigEditorController::busyStateChanged, editor, [&] {
		++calls;
		QVERIFY(editor->isSaving());
		editor->discard();
	}, Qt::SingleShotConnection);
	QTest::mouseClick(f.window, Qt::LeftButton, Qt::NoModifier, save->mapToScene(save->boundingRect().center()).toPoint());
	QTRY_COMPARE(calls, 1);
	QTRY_COMPARE(failed.size() + saved.size(), 1);
	QCOMPARE(failed.size(), 1);
	QCOMPARE(f.stub.saveConfigCalls(), 0);
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	QVERIFY(editor->canEdit() && !editor->isBusy() && !editor->isDirty());
	editor->setValueAt({u"delay"_s}, 8);
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "triggerSave"));
	QTRY_COMPARE(saved.size(), 1);
	QCOMPARE(f.stub.saveConfigCalls(), 1);
	QVERIFY(!f.stub.lastSave.contains(u"release_ids"_s));
	QCOMPARE(failed.size(), 1);
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configWrongReceiptCancelsContinuation()
{
	ConfigWindow f;
	f.stub.configChanges = {configPin(u"model"_s)};
	const auto original = uR"({"model":"p/a","delay":2})"_s;
	f.open(original);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	QSignalSpy failed(editor, &workspace::ConfigEditorController::saveFailed);
	QSignalSpy saved(editor, &workspace::ConfigEditorController::saved);
	auto* reset = f.item(u"generalModelRow_reset"_s);
	QVERIFY(reset && QMetaObject::invokeMethod(reset, "clicked"));
	QTRY_VERIFY(editor->canUndoReset() && editor->isDirty());
	QVERIFY(editor->rawText() == original);
	f.stub.staleConfigSave = true;
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "requestClose"));
	auto* save = f.item(u"configDirtySaveButton"_s);
	QVERIFY(save && save->isVisible() && save->isEnabled());
	QTRY_VERIFY(f.dirtySaveExposed(save));
	QTest::mouseClick(f.window, Qt::LeftButton, Qt::NoModifier, save->mapToScene(save->boundingRect().center()).toPoint());
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QTRY_COMPARE(failed.size() + saved.size(), 1);
	QCOMPARE(failed.size(), 1);
	QVERIFY(f.stub.lastSave.value(u"release_ids"_s).toArray() == QJsonArray{u"pin-model"_s});
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	QVERIFY(editor->isDirty() && !editor->canEdit() && editor->canUndoReset());
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "triggerSave"));
	QVERIFY(!editor->isBusy());
	editor->discard();
	editor->reloadFromDisk();
	QTRY_VERIFY(editor->canEdit());
	QCOMPARE(f.stub.saveConfigCalls(), 1);
	editor->setValueAt({u"delay"_s}, 8);
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "triggerSave"));
	QTRY_COMPARE(saved.size(), 1);
	QCOMPARE(f.stub.saveConfigCalls(), 2);
	QCOMPARE(failed.size(), 1);
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configExtraResetNeedsConsent()
{
	ConfigWindow f;
	auto pin = configPin(u"visible"_s);
	pin.insert(u"path"_s, QJsonArray{u"agent"_s, u"a"_s, u"can_spawn"_s});
	auto hidden = configPin(u"redacted"_s);
	hidden.insert(u"path"_s, QJsonArray{});
	hidden.insert(u"kind"_s, u"removed"_s);
	f.stub.configChanges = {pin, hidden};
	const auto original = uR"({"agent":{"a":{"can_spawn":true}}})"_s;
	f.stub.previewText = uR"({"agent":{"a":{"spawn":false}}})"_s;
	f.open(original);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	const auto overlayItem = [&](const QString& name) {
		return findItem(f.window->contentItem(), [&](auto* node) { return node->objectName() == name && node->isVisible(); });
	};
	const auto click = [&](const QString& name) {
		auto* button = f.item(name);
		return button && button->isEnabled() && button->isVisible() && QMetaObject::invokeMethod(button, "clicked");
	};
	const auto review = [&] {
		f.stub.previewRelease = QJsonArray{pin.value(u"id"_s), hidden.value(u"id"_s)};
		QTRY_VERIFY(f.item(u"configResetChange0"_s));
		QVERIFY(click(u"configResetChange0"_s));
		QTRY_VERIFY(!f.stub.previewRelease);
		QTRY_VERIFY(!editor->resetReview().isEmpty());
		QTRY_VERIFY(overlayItem(u"configExtraResetCancel"_s) && overlayItem(u"configExtraResetCancel"_s)->hasActiveFocus());
		QVERIFY(editor->isBusy() && !editor->isLoading() && !editor->isSaving());
		QVERIFY(f.stub.lastPreview.value(u"target"_s).toObject().value(u"ids"_s).toArray() == QJsonArray{pin.value(u"id"_s)});
	};
	QVERIFY(click(u"configSubscriptionChangesButton"_s));
	review();
	auto* text = overlayItem(u"configExtraResetMessage"_s);
	QVERIFY(text);
	const auto message = text->property("text").toString();
	QVERIFY(message.contains(u"1 other changes (1 hidden)"_s));
	QVERIFY(!message.contains(u"pin-"_s) && !message.contains(u"spawn"_s) && !message.contains(u"example.org"_s));
	QTest::keyClick(f.window, Qt::Key_S, Qt::ControlModifier);
	QTest::keyClick(f.window, Qt::Key_S, Qt::MetaModifier);
	QTest::keyClick(f.window, Qt::Key_Return);
	QTRY_VERIFY(!editor->isBusy());
	QTRY_VERIFY(!overlayItem(u"configExtraResetCancel"_s));
	review();
	QTest::keyClick(f.window, Qt::Key_Escape);
	QTRY_VERIFY(!editor->isBusy());
	review();
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "requestClose"));
	QTRY_VERIFY(!editor->isBusy());
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	QVERIFY(editor->rawText() == original && !editor->isDirty() && !editor->canUndoReset());
	review();
	auto* accept = overlayItem(u"configExtraResetAccept"_s);
	QVERIFY(accept);
	QTest::mouseClick(f.window, Qt::LeftButton, Qt::NoModifier, accept->mapToScene(accept->boundingRect().center()).toPoint());
	QTRY_VERIFY(editor->canUndoReset() && editor->isDirty());
	QVERIFY(editor->rawText() == f.stub.previewText);
	QVERIFY(click(u"configUndoResetButton"_s));
	QVERIFY(!editor->isDirty());
	QVERIFY(click(u"configRedoResetButton"_s));
	QVERIFY(editor->isDirty());
	QCOMPARE(f.stub.saveConfigCalls(), 0);
	const auto released = QJsonArray{pin.value(u"id"_s), hidden.value(u"id"_s)};
	QVERIFY(click(u"configSaveButton"_s));
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QTRY_VERIFY(!editor->isDirty() && !editor->isBusy());
	QVERIFY(f.stub.lastSave.value(u"release_ids"_s).toArray() == released);

	// A fresh subscription state on the same connection needs a new decision.
	f.stub.configChanges = {pin, hidden};
	f.stub.setConfigRawText(original);
	++f.stub.configGeneration;
	editor->loadFile(u"ref.json"_s);
	QTRY_VERIFY(!editor->isBusy());
	QVERIFY(click(u"configSubscriptionChangesButton"_s));
	review();
	f.stub.setReadOnly(true);
	f.fake.socket()->close();
	QTRY_VERIFY(f.workspace->isReadOnly() && f.workspace->dialog().isEmpty());
	QVERIFY(editor->resetReview().isEmpty() && !editor->isBusy() && !editor->canEdit());
	QCOMPARE(f.stub.saveConfigCalls(), 1);
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configRejectedSaveCancelsContinuation()
{
	ConfigWindow f;
	f.stub.configChanges = {configPin(u"model"_s)};
	const QString original = uR"({"model":"p/a","delay":2})"_s;
	f.open(original);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	QSignalSpy failures(editor, &workspace::ConfigEditorController::saveFailed);
	auto* reset = f.item(u"generalModelRow_reset"_s);
	QVERIFY(reset && QMetaObject::invokeMethod(reset, "clicked"));
	QTRY_VERIFY(editor->canUndoReset() && editor->isDirty());
	QCOMPARE(f.stub.saveConfigCalls(), 0);
	f.stub.rejectConfigSave = true;
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "requestClose"));
	auto* save = f.item(u"configDirtySaveButton"_s);
	QVERIFY(save && save->isVisible() && save->isEnabled());
	QVERIFY(QMetaObject::invokeMethod(save, "clicked"));
	QTRY_COMPARE(failures.size(), 1);
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	QVERIFY(editor->isDirty() && editor->canEdit() && editor->canUndoReset());
	QCOMPARE(f.stub.savedConfigRawText(), original);
	QCOMPARE(f.stub.saveConfigCalls(), 1);
	const QJsonArray released{u"pin-model"_s};
	QCOMPARE(f.stub.lastSave.value(u"release_ids"_s).toArray(), released);

	// A later ordinary save must not resume the rejected close operation.
	f.stub.rejectConfigSave = false;
	editor->setValueAt({u"delay"_s}, 6);
	QVERIFY(QMetaObject::invokeMethod(f.dialog, "triggerSave"));
	QTRY_VERIFY(!editor->isDirty() && !editor->isBusy());
	QCOMPARE(f.stub.saveConfigCalls(), 2);
	QCOMPARE(f.stub.lastSave.value(u"release_ids"_s).toArray(), released);
	QCOMPARE(editor->valueAt({u"delay"_s}).toInt(), 6);
	QCOMPARE(f.workspace->dialog(), u"config"_s);
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configReadOnlyReconnectCanQuit()
{
	ConfigWindow f;
	f.stub.rejectConfigRead = true;
	f.open(u"{}"_s, false);
	QVERIFY(f.dialog);
	auto* editor = f.workspace->configEditor();
	QVERIFY(!editor->canEdit());
	f.dialog->forceActiveFocus();
	QTest::keyClick(f.window, Qt::Key_S, Qt::ControlModifier);
	QTest::keyClick(f.window, Qt::Key_S, Qt::MetaModifier);
	QVERIFY(!editor->isBusy());
	f.stub.rejectConfigRead = false;
	editor->reloadFromDisk();
	QTRY_VERIFY(editor->canEdit());
	f.stub.rejectConfigRead = true;
	auto* select = f.item(u"configProfileSelect"_s);
	QVERIFY(select && QMetaObject::invokeMethod(select, "chooseOption", Q_ARG(QVariant, u"team.json"_s)));
	QTRY_VERIFY(!editor->isBusy());
	QCOMPARE(select->property("value").toString(), u"ref.json"_s);
	editor->setStringAt({u"model"_s}, u"p/private-draft"_s);
	QVERIFY(editor->isDirty());
	f.stub.setReadOnly(true);
	f.fake.socket()->close();
	QTRY_VERIFY(f.workspace->isReadOnly());
	QTRY_VERIFY(f.workspace->dialog().isEmpty());
	QVERIFY(!editor->isDirty() && !editor->isBusy() && !editor->canEdit());
	QVERIFY(!editor->rawText().contains(u"private-draft"_s));
	QCOMPARE(f.stub.saveConfigCalls(), 0);
	QVERIFY(f.window->close());
	QVERIFY(f.warnings.isEmpty());
}

void TestMainWindow::configDialogSubscriptionBarDraftAndZeroWarnings()
{
	MainFixture f;
	const QString secretUrl = u"https://user:secret@example.com/ref/secret-token?key=topsecret"_s;
	f.stub.setConfigSubscription(QJsonObject{
		{u"name"_s, u"Team config"_s},
		{u"url"_s, secretUrl},
		{u"auto_update"_s, true},
		{u"interval_minutes"_s, 60},
		{u"update_on_startup"_s, true},
		{u"last_checked_at"_s, 1760000060000LL},
		{u"last_updated_at"_s, 1760000060000LL},
		{u"last_error"_s, u"HTTP 502 Bad Gateway"_s},
	});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(960, 720);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};

	f.workspace->commands()->run(u"config"_s);
	QQuickItem* configDialog = nullptr;
	QTRY_VERIFY([&] {
		configDialog = findByName(window->contentItem(), u"configDialog"_s);
		return configDialog != nullptr && !f.workspace->configEditor()->isLoading();
	}());

	QQuickItem* panel = findByName(configDialog, u"configDialogPanel"_s);
	QQuickItem* subBar = findByName(configDialog, u"configSubscriptionBar"_s);
	QQuickItem* subErrorRow = findByName(configDialog, u"configSubscriptionErrorRow"_s);
	QQuickItem* subscribeBtn = findByName(configDialog, u"configSubscribeButton"_s);
	QQuickItem* draftBanner = findByName(configDialog, u"configSubscriptionDraftBanner"_s);
	QQuickItem* subHostLabel = findByName(subBar, u"configSubscriptionHostLabel"_s);
	QQuickItem* subChangesBtn = findByName(subBar, u"configSubscriptionChangesButton"_s);
	QQuickItem* subResetAllBtn = findByName(subBar, u"configResetAllButton"_s);
	QQuickItem* subEditBtn = findByName(subBar, u"configSubscriptionEditButton"_s);
	QQuickItem* subUnlinkBtn = findByName(subBar, u"configSubscriptionUnlinkButton"_s);
	QVERIFY(panel && subBar && subErrorRow && subscribeBtn && draftBanner);
	QVERIFY(subHostLabel && subChangesBtn && subResetAllBtn && subEditBtn && subUnlinkBtn);
	QVERIFY(subBar->isVisible());
	QVERIFY(subErrorRow->isVisible());
	QVERIFY(!subscribeBtn->isVisible());
	QVERIFY(!draftBanner->isVisible());
	QVERIFY(subHostLabel->isVisible());
	const QString displayedHost = subHostLabel->property("text").toString();
	QCOMPARE(displayedHost, u"example.com"_s);
	QVERIFY(!displayedHost.contains(u"user"_s));
	QVERIFY(!displayedHost.contains(u"secret"_s));
	QVERIFY(!displayedHost.contains(u"secret-token"_s));
	QVERIFY(!displayedHost.contains(u"topsecret"_s));

	const QString expectedTimestamp = configDialog->property("subscriptionTimestampText").toString();
	QVERIFY(!expectedTimestamp.isEmpty());
	QQuickItem* subTimeLabel = findItem(subBar, [&expectedTimestamp](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickText")
		       && item->property("text").toString() == expectedTimestamp;
	});
	QVERIFY(subTimeLabel && subTimeLabel->isVisible());

	const auto rectInBar = [subBar](QQuickItem* item) {
		const QPointF topLeft = item->mapToItem(subBar, QPointF(0.0, 0.0));
		return QRectF(topLeft.x(), topLeft.y(), item->width(), item->height());
	};
	const auto assertInsideAndDisjoint = [&](const QList<QQuickItem*>& items) {
		QList<QRectF> rects;
		rects.reserve(items.size());
		for(QQuickItem* item : items)
		{
			QVERIFY(item && item->isVisible());
			const QRectF r = rectInBar(item);
			QVERIFY(r.width() > 0.0 && r.height() > 0.0);
			QVERIFY(r.left() >= -0.5 && r.top() >= -0.5);
			QVERIFY(r.right() <= subBar->width() + 0.5 && r.bottom() <= subBar->height() + 0.5);
			for(const QRectF& prior : std::as_const(rects))
			{
				const bool separated = r.right() <= prior.left() + 0.5 || prior.right() <= r.left() + 0.5
				                       || r.bottom() <= prior.top() + 0.5 || prior.bottom() <= r.top() + 0.5;
				QVERIFY2(separated, "Subscription bar items overlapped");
			}
			rects.append(r);
		}
	};

	// Wide panel (860 px): metadata, reset group, and edit group share one row with reset left of edit and no second-row gap.
	QTRY_VERIFY(std::abs(panel->width() - 860.0) < 1.5);
	QTRY_VERIFY(rectInBar(subHostLabel).width() > 0.0 && rectInBar(subEditBtn).width() > 0.0);
	const QRectF wideHost = rectInBar(subHostLabel);
	const QRectF wideReset = rectInBar(subResetAllBtn);
	const QRectF wideEdit = rectInBar(subEditBtn);
	const QRectF wideError = rectInBar(subErrorRow);
	QVERIFY(std::abs(wideHost.center().y() - wideReset.center().y()) <= 3.0);
	QVERIFY(std::abs(wideReset.center().y() - wideEdit.center().y()) <= 3.0);
	QVERIFY(wideReset.right() <= wideEdit.left() + 0.5);
	QVERIFY(wideError.top() - std::max(wideHost.bottom(), wideEdit.bottom()) <= 12.0);
	assertInsideAndDisjoint({subHostLabel, subTimeLabel, subChangesBtn, subResetAllBtn, subEditBtn, subUnlinkBtn, subErrorRow});

	// Narrow panels (480 px and 360 px): metadata and actions stack by group without overlap or overflow; host & timestamp stay visible.
	window->setMinimumWidth(360);
	for(const auto& narrow : std::initializer_list<std::pair<int, qreal>>{{528, 480.0}, {384, 360.0}})
	{
		window->resize(narrow.first, 720);
		QTRY_VERIFY(std::abs(panel->width() - narrow.second) < 1.5);
		QTRY_VERIFY(rectInBar(subChangesBtn).top() >= rectInBar(subHostLabel).bottom() + 2.0);
		QVERIFY(subHostLabel->isVisible() && subTimeLabel->isVisible());
		QTRY_VERIFY(rectInBar(subUnlinkBtn).right() <= subBar->width() + 0.5 && rectInBar(subTimeLabel).right() <= subBar->width() + 0.5);
		assertInsideAndDisjoint({subHostLabel, subTimeLabel, subChangesBtn, subResetAllBtn, subEditBtn, subUnlinkBtn, subErrorRow});
	}
	window->resize(960, 720);
	QTRY_VERIFY(std::abs(panel->width() - 860.0) < 1.5);

	// No tooltip under the subscription bar may expose the full URL or secret segments.
	for(QObject* child : subBar->findChildren<QObject*>())
	{
		if(!QByteArray(child->metaObject()->className()).startsWith("PlainToolTip"))
		{
			continue;
		}
		const QString tip = child->property("text").toString();
		QVERIFY2(tip != secretUrl && !tip.contains(u"secret-token"_s) && !tip.contains(u"topsecret"_s),
		         "Subscription bar tooltip exposed URL or secret token");
	}

	// An upstream field is not itself an override. A field reset must request a draft,
	// not remove the key like the corresponding local FormRow.
	auto* editor = f.workspace->configEditor();
	auto* resetModel = findByName(configDialog, u"generalModelRow_reset"_s);
	QVERIFY(resetModel && !resetModel->isVisible());
	editor->setStringAt({u"model"_s}, u"p/local"_s);
	QTRY_VERIFY(resetModel->isVisible());
	QVERIFY(QMetaObject::invokeMethod(resetModel, "clicked"));
	QTRY_VERIFY(editor->canUndoReset());
	QVERIFY(editor->contains({u"model"_s}));
	QVERIFY(!editor->isDirty());
	QVERIFY(QMetaObject::invokeMethod(findByName(configDialog, u"configUndoResetButton"_s), "clicked"));
	QVERIFY(editor->isDirty());
	QVERIFY(QMetaObject::invokeMethod(subResetAllBtn, "clicked"));
	QVERIFY(!editor->isBusy());
	QVERIFY(editor->isDirty());
	QVERIFY(configDialog->property("confirmingReset").toBool());
	QQuickItem* confirmResetBtn = findByName(subBar, u"configConfirmResetAllButton"_s);
	QVERIFY(confirmResetBtn && confirmResetBtn->isVisible());
	QQuickItem* confirmRow = confirmResetBtn->parentItem();
	QVERIFY(confirmRow);
	QQuickItem* cancelResetBtn = findItem(confirmRow, [confirmResetBtn](QQuickItem* item) {
		return item != confirmResetBtn && item->isVisible() && item->property("text").toString() == u"Cancel"_s;
	});
	QVERIFY(cancelResetBtn && cancelResetBtn->isVisible());
	QTRY_VERIFY(confirmResetBtn->width() > 0.0 && cancelResetBtn->width() > 0.0
	            && rectInBar(confirmResetBtn).top() >= rectInBar(subEditBtn).bottom() + 2.0);
	assertInsideAndDisjoint({subHostLabel, subChangesBtn, subEditBtn, subUnlinkBtn, confirmResetBtn, cancelResetBtn, subErrorRow});
	QVERIFY(QMetaObject::invokeMethod(cancelResetBtn, "clicked"));
	QVERIFY(!configDialog->property("confirmingReset").toBool());
	QVERIFY(editor->isDirty());
	QCOMPARE(f.stub.saveConfigCalls(), 0);

	QVERIFY(QMetaObject::invokeMethod(subResetAllBtn, "clicked"));
	QVERIFY(configDialog->property("confirmingReset").toBool());
	QVERIFY(QMetaObject::invokeMethod(confirmResetBtn, "clicked"));
	QTRY_VERIFY(!editor->isDirty());
	QCOMPARE(f.stub.saveConfigCalls(), 0);

	// Dirty edit triggers draft banner immediately.
	f.workspace->configEditor()->setStringAt({u"$name"_s}, u"Local Override"_s);
	QVERIFY(f.workspace->configEditor()->isDirty());
	QTRY_VERIFY(draftBanner->isVisible());

	// Saving does not unlink.
	QMetaObject::invokeMethod(configDialog, "triggerSave");
	QTRY_COMPARE(f.stub.saveConfigCalls(), 1);
	QTRY_VERIFY(!f.workspace->configEditor()->isDirty());
	QVERIFY(f.workspace->configEditor()->isSelectedFileSubscribed());
	QVERIFY(subBar->isVisible());
	QTRY_VERIFY(!draftBanner->isVisible());
	QVERIFY(!subscribeBtn->isVisible());
	QVERIFY2(warningSpy.isEmpty(), "ConfigDialog subscription UI emitted QML warnings");
}

void TestMainWindow::doubleEscapeInterruptsEvenWhenConversationCardHasFocus()
{
	MainFixture f;
	const QJsonObject busyInfo = sessionInfoJson(u"ses_a"_s, {.title = u"Session ses_a"_s, .createdAt = 1, .state = u"busy"_s, .attached = 1});
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, busyInfo}}}});
	ChatSession* session = f.workspace->current();
	QVERIFY(session != nullptr);
	QTRY_VERIFY(session->isBusy());

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 700);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();

	QQuickItem* prose = nullptr;
	QTRY_VERIFY([&] {
		prose = findItem(window->contentItem(), [](QQuickItem* item) {
			return item->isVisible()
			       && QByteArray(item->metaObject()->className()).startsWith("ProseText_QMLTYPE")
			       && item->property("markdownSource").toString().contains(u"Reply "_s);
		});
		return prose != nullptr;
	}());
	prose->forceActiveFocus();
	QTRY_VERIFY(prose->hasActiveFocus());

	const auto abortCount = [&] {
		int count = 0;
		for(const QJsonObject& req : f.fake.requests())
		{
			if(req.value(u"op"_s).toString() == u"abort"_s && req.value(u"session_id"_s).toString() == u"ses_a"_s)
			{
				++count;
			}
		}
		return count;
	};

	QVERIFY(!session->composer()->isInterruptArmed());
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(session->composer()->isInterruptArmed());
	QCOMPARE(abortCount(), 0);

	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_COMPARE(abortCount(), 1);
	QVERIFY(!session->composer()->isInterruptArmed());
	QVERIFY2(warningSpy.isEmpty(), "Double-Escape interrupt from ProseText focus emitted QML warnings");
}

void TestMainWindow::sessionToolGoalFileChipOpensPreviewDialog()
{
	MainFixture f;
	const QString boundPath = u"/repo/docs/plan.md"_s;
	const QString mdBody = u"# Plan\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n```mermaid\ngraph LR\n  A-->B\n```\n"_s;
	int fetchCalls = 0;
	f.stub.setGoalFileHandler([&](const QJsonObject& req) {
		++fetchCalls;
		QCOMPARE(req.value(u"session_id"_s).toString(), u"ses_a"_s);
		QCOMPARE(req.value(u"message_id"_s).toString(), u"a_goal_preview"_s);
		QCOMPARE(req.value(u"call_id"_s).toString(), u"c_with_meta"_s);
		QCOMPARE(req.value(u"path"_s).toString(), boundPath);
		f.fake.respond(req, {{u"file"_s, QJsonObject{{u"type"_s, u"text"_s},
		                                             {u"path"_s, boundPath},
		                                             {u"bytes"_s, mdBody.toUtf8().size()},
		                                             {u"text"_s, mdBody}}}});
	});
	const auto makeToolPart = [](const QString& callId, const QJsonObject& input, const QJsonObject& meta) {
		return QJsonObject{{u"type"_s, u"tool"_s},
		                   {u"call_id"_s, callId},
		                   {u"name"_s, u"create_session"_s},
		                   {u"purpose"_s, u"Spawn worker"_s},
		                   {u"input"_s, input},
		                   {u"state"_s, u"done"_s},
		                   {u"output"_s, u"Created session \"worker\" (id ses_b)."_s},
		                   {u"meta"_s, meta},
		                   {u"time"_s, 1}};
	};
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"a_goal_preview"_s},
	                                                               {u"role"_s, u"assistant"_s},
	                                                               {u"time"_s, 310},
	                                                               {u"time_end"_s, 311},
	                                                               {u"parts"_s, QJsonArray{
	                                                                   makeToolPart(u"c_with_meta"_s,
	                                                                                QJsonObject{{u"name"_s, u"worker"_s},
	                                                                                            {u"prompt"_s, u"Run"_s},
	                                                                                            {u"goal_files"_s, QJsonArray{u"docs/plan.md"_s}}},
	                                                                                QJsonObject{{u"session_id"_s, u"ses_b"_s},
	                                                                                            {u"goal_files"_s, QJsonArray{boundPath}}}),
	                                                                   makeToolPart(u"c_no_meta"_s,
	                                                                                QJsonObject{{u"name"_s, u"legacy"_s},
	                                                                                            {u"prompt"_s, u"Old"_s},
	                                                                                            {u"goal_files"_s, QJsonArray{u"docs/old.md"_s}}},
	                                                                                QJsonObject{{u"session_id"_s, u"ses_c"_s}})
	                                                               }}}}}}});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 900);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findToolByCallId = [&](const QString& callId) {
		return findItem(window->contentItem(), [&](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ToolBlock_QMLTYPE")
			       && item->property("callId").toString() == callId;
		});
	};
	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};

	QQuickItem* boundBlock = nullptr;
	QQuickItem* legacyBlock = nullptr;
	QTRY_VERIFY([&] {
		boundBlock = findToolByCallId(u"c_with_meta"_s);
		legacyBlock = findToolByCallId(u"c_no_meta"_s);
		return boundBlock && legacyBlock;
	}());
	QVERIFY(QMetaObject::invokeMethod(boundBlock, "toggleExpanded"));
	QVERIFY(QMetaObject::invokeMethod(legacyBlock, "toggleExpanded"));
	QTRY_VERIFY([&] {
		QQuickItem* body = findByName(boundBlock, u"toolCardBody"_s);
		return boundBlock->property("open").toBool() && !boundBlock->property("folding").toBool()
		       && body && qFuzzyCompare(body->property("openProgress").toReal(), 1.0) && body->height() > 0.0;
	}());
	QTRY_VERIFY([&] {
		QQuickItem* body = findByName(legacyBlock, u"toolCardBody"_s);
		return legacyBlock->property("open").toBool() && !legacyBlock->property("folding").toBool()
		       && body && qFuzzyCompare(body->property("openProgress").toReal(), 1.0) && body->height() > 0.0;
	}());

	QQuickItem* boundChip = findByName(boundBlock, u"sessionToolGoalFileChip"_s);
	QQuickItem* legacyChip = findByName(legacyBlock, u"sessionToolGoalFileChip"_s);
	QVERIFY(boundChip && legacyChip);
	QVERIFY(boundChip->property("previewable").toBool());
	QVERIFY(!legacyChip->property("previewable").toBool());
	QTRY_VERIFY(boundChip->width() > 0.0 && boundChip->height() > 0.0);

	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, boundChip->mapToScene(QPointF(boundChip->width() / 2.0, boundChip->height() / 2.0)).toPoint());
	QTRY_COMPARE(f.workspace->dialog(), u"goal-file"_s);
	const QVariantMap args = f.workspace->dialogArgs();
	QCOMPARE(args.value(u"sessionId"_s).toString(), u"ses_a"_s);
	QCOMPARE(args.value(u"messageId"_s).toString(), u"a_goal_preview"_s);
	QCOMPARE(args.value(u"callId"_s).toString(), u"c_with_meta"_s);
	QCOMPARE(args.value(u"path"_s).toString(), boundPath);

	QQuickItem* contentItem = nullptr;
	QTRY_VERIFY([&] {
		contentItem = findByName(window->contentItem(), u"goalFileContent"_s);
		return contentItem && contentItem->isVisible() && fetchCalls == 1;
	}());
	const QVariantList segments = contentItem->property("segments").toList();
	bool hasTable = false;
	bool hasMermaid = false;
	for(const QVariant& entry : segments)
	{
		const QVariantMap seg = entry.toMap();
		const QString kind = seg.value(u"kind"_s).toString();
		if(kind == u"table"_s)
		{
			hasTable = true;
		}
		if(kind == u"code"_s && seg.value(u"language"_s).toString() == u"mermaid"_s)
		{
			hasMermaid = true;
		}
	}
	QVERIFY(hasTable);
	QVERIFY(hasMermaid);
	QVERIFY2(warningSpy.isEmpty(), "Goal file preview dialog emitted QML warnings");
}

void TestMainWindow::goalFileDialogShowsErrorAndRetries()
{
	MainFixture f;
	const QString boundPath = u"/repo/src/main.rs"_s;
	const QString sourceText = u"fn main() {}\n"_s;
	int attempt = 0;
	f.stub.setGoalFileHandler([&](const QJsonObject& req) {
		++attempt;
		if(attempt == 1)
		{
			f.fake.fail(req, u"Cannot read goal file: No such file or directory"_s);
			return;
		}
		f.fake.respond(req, {{u"file"_s, QJsonObject{{u"type"_s, u"text"_s},
		                                             {u"path"_s, boundPath},
		                                             {u"bytes"_s, sourceText.toUtf8().size()},
		                                             {u"text"_s, sourceText}}}});
	});
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_a"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"a_goal_err"_s},
	                                                               {u"role"_s, u"assistant"_s},
	                                                               {u"time"_s, 320},
	                                                               {u"time_end"_s, 321},
	                                                               {u"parts"_s, QJsonArray{QJsonObject{
	                                                                   {u"type"_s, u"tool"_s},
	                                                                   {u"call_id"_s, u"c_err"_s},
	                                                                   {u"name"_s, u"create_session"_s},
	                                                                   {u"purpose"_s, u"Spawn"_s},
	                                                                   {u"input"_s, QJsonObject{{u"name"_s, u"worker"_s}, {u"prompt"_s, u"Run"_s}, {u"goal_files"_s, QJsonArray{boundPath}}}},
	                                                                   {u"state"_s, u"done"_s},
	                                                                   {u"output"_s, u"Created session \"worker\" (id ses_b)."_s},
	                                                                   {u"meta"_s, QJsonObject{{u"session_id"_s, u"ses_b"_s}, {u"goal_files"_s, QJsonArray{boundPath}}}},
	                                                                   {u"time"_s, 1}}}}}}}}});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 900);
	QVERIFY(QTest::qWaitForWindowExposed(window));

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	f.workspace->openDialog(u"goal-file"_s, {{u"sessionId"_s, u"ses_a"_s}, {u"messageId"_s, u"a_goal_err"_s}, {u"callId"_s, u"c_err"_s}, {u"path"_s, boundPath}});
	QQuickItem* errorBox = nullptr;
	QQuickItem* errorText = nullptr;
	QQuickItem* retryBtn = nullptr;
	QTRY_VERIFY([&] {
		errorBox = findByName(window->contentItem(), u"goalFileError"_s);
		errorText = findByName(window->contentItem(), u"goalFileErrorText"_s);
		retryBtn = findByName(window->contentItem(), u"goalFileRetry"_s);
		return errorBox && errorBox->isVisible() && errorText && retryBtn && retryBtn->isVisible() && attempt == 1;
	}());
	QVERIFY(errorText->property("text").toString().contains(u"No such file or directory"_s));
	QQuickItem* goalDialog = findByName(window->contentItem(), u"goalFileDialog"_s);
	QVERIFY(goalDialog);
	QQuickItem* panel = findByTypePrefix(goalDialog, "QQuickRectangle");
	QQuickItem* scroller = findByTypePrefix(goalDialog, "QQuickFlickable");
	QVERIFY(panel && scroller);
	QTRY_VERIFY([&] {
		const qreal chromeHeight = panel->height() - scroller->height();
		const qreal targetPanelHeight = std::min(goalDialog->property("maxPanelHeight").toReal(),
		                                         chromeHeight + scroller->property("contentHeight").toReal());
		return qFuzzyCompare(panel->scale(), 1.0)
		       && qFuzzyCompare(panel->property("dropOffset").toReal() + 1.0, 1.0)
		       && std::abs(panel->height() - targetPanelHeight) <= 1.0;
	}());

	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, retryBtn->mapToScene(QPointF(retryBtn->width() / 2.0, retryBtn->height() / 2.0)).toPoint());
	QQuickItem* contentItem = nullptr;
	QTRY_VERIFY([&] {
		contentItem = findByName(window->contentItem(), u"goalFileContent"_s);
		return contentItem && contentItem->isVisible() && attempt == 2;
	}());
	const QVariantList segments = contentItem->property("segments").toList();
	QCOMPARE(segments.size(), 1);
	const QVariantMap codeSeg = segments.at(0).toMap();
	QCOMPARE(codeSeg.value(u"kind"_s).toString(), u"code"_s);
	QCOMPARE(codeSeg.value(u"language"_s).toString(), u"rs"_s);
	QCOMPARE(codeSeg.value(u"content"_s).toString(), sourceText);
	QVERIFY(!errorBox->isVisible());
	QVERIFY2(warningSpy.isEmpty(), "Goal file retry flow emitted QML warnings");
}

void TestMainWindow::goalFileDialogImageZoomAndEscOrder()
{
	MainFixture f;
	const QString boundPath = u"/repo/shot.png"_s;
	f.stub.setGoalFileHandler([&](const QJsonObject& req) {
		f.fake.respond(req, {{u"file"_s, QJsonObject{{u"type"_s, u"image"_s},
		                                             {u"path"_s, boundPath},
		                                             {u"bytes"_s, 70},
		                                             {u"image"_s, QJsonObject{{u"mime"_s, u"image/png"_s}, {u"data"_s, Png1x1Base64}, {u"size"_s, 70}}}}}});
	});

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 900);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	f.workspace->openDialog(u"goal-file"_s, {{u"sessionId"_s, u"ses_a"_s}, {u"messageId"_s, u"a_img"_s}, {u"callId"_s, u"c_img"_s}, {u"path"_s, boundPath}});
	constexpr int ImageReady = 1;
	QQuickItem* previewImage = nullptr;
	QTRY_VERIFY([&] {
		previewImage = findByName(window->contentItem(), u"goalFileImage"_s);
		return previewImage && previewImage->isVisible() && previewImage->property("status").toInt() == ImageReady && previewImage->height() > 0.0;
	}());
	// Wait for the dialog's open and height transitions to finish so the image center lies inside scroller.
	QQuickItem* goalDialog = findByName(window->contentItem(), u"goalFileDialog"_s);
	QVERIFY(goalDialog);
	QQuickItem* panel = findByTypePrefix(goalDialog, "QQuickRectangle");
	QQuickItem* scroller = findByTypePrefix(goalDialog, "QQuickFlickable");
	QVERIFY(panel && scroller);
	QTRY_VERIFY([&] {
		const qreal chromeHeight = panel->height() - scroller->height();
		const qreal targetPanelHeight = std::min(goalDialog->property("maxPanelHeight").toReal(),
		                                         chromeHeight + scroller->property("contentHeight").toReal());
		const QPointF center = previewImage->mapToScene(QPointF(previewImage->width() / 2.0, previewImage->height() / 2.0));
		const QPointF scrollerTopLeft = scroller->mapToScene(QPointF(0.0, 0.0));
		const bool settled = qFuzzyCompare(panel->scale(), 1.0)
		                     && qFuzzyCompare(panel->property("dropOffset").toReal() + 1.0, 1.0)
		                     && std::abs(panel->height() - targetPanelHeight) <= 1.0;
		const bool inScroller = center.y() > scrollerTopLeft.y() + 4.0
		                        && center.y() < scrollerTopLeft.y() + scroller->height() - 4.0;
		return settled && inScroller;
	}());

	const auto clickImage = [&] {
		QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, previewImage->mapToScene(QPointF(previewImage->width() / 2.0, previewImage->height() / 2.0)).toPoint());
	};
	clickImage();
	QPointer<QQuickItem> lightbox;
	QTRY_VERIFY([&] {
		lightbox = findByTypePrefix(window->contentItem(), "Lightbox");
		return lightbox && lightbox->property("shown").toBool();
	}());
	QTRY_VERIFY(lightbox && qFuzzyCompare(lightbox->opacity(), 1.0));

	// Clicking the lightbox scrim closes only the lightbox, not GoalFileDialog.
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, lightbox->mapToScene(QPointF(20.0, 20.0)).toPoint());
	QTRY_VERIFY(findByTypePrefix(window->contentItem(), "Lightbox") == nullptr);
	QCOMPARE(f.workspace->dialog(), u"goal-file"_s);

	// Re-open lightbox and verify Esc closes lightbox first, then GoalFileDialog.
	clickImage();
	QTRY_VERIFY([&] {
		lightbox = findByTypePrefix(window->contentItem(), "Lightbox");
		return lightbox && lightbox->property("shown").toBool();
	}());
	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(!lightbox || !lightbox->property("shown").toBool());
	QCOMPARE(f.workspace->dialog(), u"goal-file"_s);

	QTest::keyClick(window, Qt::Key_Escape);
	QTRY_VERIFY(f.workspace->dialog().isEmpty());
	QVERIFY2(warningSpy.isEmpty(), "Goal file image zoom or Esc ordering emitted QML warnings");
}

void TestMainWindow::goalFileDialogWorksInReadOnlyMode()
{
	QTemporaryDir dir;
	FakeBackend fake;
	StubMainServer stub(fake);
	stub.setReadOnly(true);
	const QString boundPath = u"/repo/notes.md"_s;
	stub.setGoalFileHandler([&](const QJsonObject& req) {
		fake.respond(req, {{u"file"_s, QJsonObject{{u"type"_s, u"text"_s},
		                                           {u"path"_s, boundPath},
		                                           {u"bytes"_s, 10},
		                                           {u"text"_s, u"Read only\n"_s}}}});
	});
	stub.add(u"ses_a"_s, 1);
	stub.setMessages(u"ses_a"_s, {QJsonObject{
		{u"id"_s, u"a_ro_goal"_s},
		{u"role"_s, u"assistant"_s},
		{u"time"_s, 10},
		{u"time_end"_s, 11},
		{u"parts"_s, QJsonArray{QJsonObject{
			{u"type"_s, u"tool"_s},
			{u"call_id"_s, u"c_ro"_s},
			{u"name"_s, u"create_session"_s},
			{u"purpose"_s, u"Spawn"_s},
			{u"input"_s, QJsonObject{{u"name"_s, u"worker"_s}, {u"prompt"_s, u"Inspect"_s}, {u"goal_files"_s, QJsonArray{boundPath}}}},
			{u"state"_s, u"done"_s},
			{u"output"_s, u"Created session \"worker\" (id ses_b)."_s},
			{u"meta"_s, QJsonObject{{u"session_id"_s, u"ses_b"_s}, {u"goal_files"_s, QJsonArray{boundPath}}}},
			{u"time"_s, 1}}}}}});

	refgui::cli::LaunchOptions options;
	options.directory = u"/work"_s;
	options.source = Backend::Mode::Remote{{fake.url(), u"observer"_s}};
	options.start = {.kind = refgui::cli::SessionStart::Kind::Attach, .sessionId = u"ses_a"_s};
	auto workspace = std::make_unique<Workspace>(options, dir.filePath(u"gui.json"_s));
	Workspace::setInstance(workspace.get());
	auto notifications = std::make_unique<refgui::notify::NotificationCenter>(workspace->connection().backend(),
	                                                                          refgui::notify::createPlatformNotifier());
	NotificationCenterForeign::instance = notifications.get();
	const auto cleanup = qScopeGuard([&] {
		QCoreApplication::processEvents();
		QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
		NotificationCenterForeign::instance = nullptr;
		Workspace::setInstance(nullptr);
	});
	QTRY_VERIFY(workspace->isReadOnly());

	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 900);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		toolBlock = findItem(window->contentItem(), [](QQuickItem* item) {
			return QByteArray(item->metaObject()->className()).startsWith("ToolBlock_QMLTYPE")
			       && item->property("callId").toString() == u"c_ro"_s;
		});
		return toolBlock != nullptr;
	}());
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QTRY_VERIFY([&] {
		QQuickItem* body = findByName(toolBlock, u"toolCardBody"_s);
		return toolBlock->property("open").toBool() && !toolBlock->property("folding").toBool()
		       && body && qFuzzyCompare(body->property("openProgress").toReal(), 1.0) && body->height() > 0.0;
	}());

	QQuickItem* chip = findByName(toolBlock, u"sessionToolGoalFileChip"_s);
	QVERIFY(chip);
	QVERIFY(chip->property("previewable").toBool());
	QTRY_VERIFY(chip->width() > 0.0 && chip->height() > 0.0);
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, chip->mapToScene(QPointF(chip->width() / 2.0, chip->height() / 2.0)).toPoint());
	QTRY_COMPARE(workspace->dialog(), u"goal-file"_s);
	QQuickItem* contentItem = nullptr;
	QTRY_VERIFY([&] {
		contentItem = findByName(window->contentItem(), u"goalFileContent"_s);
		return contentItem && contentItem->isVisible();
	}());
	const QVariantList segments = contentItem->property("segments").toList();
	QCOMPARE(segments.size(), 1);
	QCOMPARE(segments.at(0).toMap().value(u"content"_s).toString(), u"Read only"_s);
	QVERIFY2(warningSpy.isEmpty(), "Read-only goal file preview emitted QML warnings");
}

void TestMainWindow::restoreCardListsTheOfferUnderRunningAndEndsWhenIgnored()
{
	MainFixture f;
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"chatimage"_s, new ChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	}));
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window);
	window->resize(1000, 700);
	QVERIFY(QTest::qWaitForWindowExposed(window));
	window->requestActivate();

	const auto findByName = [](QQuickItem* root, const QString& name) {
		return findItem(root, [&name](QQuickItem* item) { return item->objectName() == name; });
	};
	auto* sidebar = findByTypePrefix(window->contentItem(), "Sidebar_QMLTYPE");
	QVERIFY(sidebar);
	QQuickItem* card = nullptr;
	QTRY_VERIFY([&] {
		card = findByName(sidebar, u"restoreCard"_s);
		return card != nullptr;
	}());
	auto* runningHeader = findByName(sidebar, u"runningSectionHeader"_s);
	auto* runningList = findByName(sidebar, u"runningList"_s);
	QVERIFY(runningHeader && runningList);
	QTRY_VERIFY(runningList->isVisible());
	// No offer: the card is invisible and leaves the list hanging on the header.
	QVERIFY(!card->isVisible());
	QCOMPARE(card->height(), 0.0);
	QTRY_VERIFY(qFuzzyCompare(runningList->y(), runningHeader->y() + runningHeader->height()));

	// The backend stopped with two sessions open and offers them back while the window is up.
	const QJsonObject sesX = sessionInfoJson(u"ses_x"_s, {.name = u"fix-ci"_s, .title = QString(), .createdAt = 3});
	const QJsonObject sesY = sessionInfoJson(u"ses_y"_s, {.title = u"Session ses_y"_s, .createdAt = 4});
	const QJsonArray offered{
		QJsonObject{{u"info"_s, sesX}, {u"interrupted"_s, true}},
		QJsonObject{{u"info"_s, sesY}, {u"interrupted"_s, false}},
	};
	f.fake.send({{u"kind"_s, u"restore_offer"_s}, {u"offer"_s, QJsonObject{{u"sessions"_s, offered}}}, {u"restored_ids"_s, QJsonArray{}}});
	QTRY_COMPARE(f.workspace->restoreOffer().size(), 2);
	QTRY_VERIFY(card->isVisible());
	QVERIFY(card->height() > 40.0);

	// The title counts the sessions; each row names one and says whether the stop cut it short.
	const auto showsText = [&card](const QString& text) {
		return findItem(card, [&text](QQuickItem* item) { return item->property("text").toString() == text; }) != nullptr;
	};
	QTRY_VERIFY([&] {
		return findItem(card, [](QQuickItem* item) { return item->property("text").toString().startsWith(u"Restore 2 session"_s); }) != nullptr;
	}());
	QVERIFY(showsText(u"fix-ci"_s));
	QVERIFY(showsText(u"Interrupted"_s));
	QVERIFY(showsText(u"Session ses_y"_s));
	QVERIFY(showsText(u"Idle"_s));

	// The card sits between the Running header and its list, and stays when Running is folded.
	QTRY_VERIFY(qFuzzyCompare(card->y(), runningHeader->y() + runningHeader->height()));
	QTRY_VERIFY(qFuzzyCompare(runningList->y(), card->y() + card->height()));
	f.workspace->settings()->setSidebarRunningExpanded(false);
	QTRY_VERIFY(!runningList->isVisible());
	QVERIFY(card->isVisible());
	f.workspace->settings()->setSidebarRunningExpanded(true);
	QTRY_VERIFY(runningList->isVisible());

	// Ignore answers the offer with a single request; the frame that ends it hides the card.
	QQuickItem* ignoreButton = findByName(card, u"restoreIgnoreButton"_s);
	QVERIFY(ignoreButton && ignoreButton->isVisible());
	QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
	                   ignoreButton->mapToScene(QPointF(ignoreButton->width() / 2.0, ignoreButton->height() / 2.0)).toPoint());
	QTRY_VERIFY(!card->isVisible());
	QCOMPARE(f.workspace->restoreOffer().size(), 0);
	int answers = 0;
	for(const QJsonObject& request : f.fake.requests())
	{
		if(request.value(u"op"_s).toString() == u"answer_restore"_s)
		{
			++answers;
			QVERIFY(!request.value(u"accept"_s).toBool(true));
		}
	}
	QCOMPARE(answers, 1);
	QTRY_COMPARE(card->height(), 0.0);
	QTRY_VERIFY(qFuzzyCompare(runningList->y(), runningHeader->y() + runningHeader->height()));
	QVERIFY2(warningSpy.isEmpty(), "The restore card emitted QML warnings");
}

void TestMainWindow::thumbnailCachesAcrossSessionSwitchAndInvalidatesOnCacheClear()
{
	class CountingChatImageProvider : public ChatImageProvider
	{
	public:
		using ChatImageProvider::ChatImageProvider;
		std::atomic_int providerRequests{0};
		QQuickImageResponse* requestImageResponse(const QString& id, const QSize& requestedSize) override
		{
			providerRequests.fetch_add(1, std::memory_order_relaxed);
			return ChatImageProvider::requestImageResponse(id, requestedSize);
		}
	};

	MainFixture f;
	f.stub.deferImages = true;
	const QString a = u"ses_a"_s;
	const QString b = u"ses_b"_s;
	const QString mid = u"user:cached"_s;
	const QString imgId = mid + u":1:0"_s;
	const QJsonObject prompt{{u"type"_s, u"text"_s}, {u"text"_s, u"See [Image 1]"_s}};
	const QJsonObject pic{{u"type"_s, u"image"_s}, {u"id"_s, imgId}, {u"mime"_s, u"image/png"_s},
	                      {u"data"_s, QString()}, {u"size"_s, 1024}, {u"name"_s, u"photo.png"_s}};
	f.stub.setMessages(a, {QJsonObject{{u"id"_s, mid}, {u"role"_s, u"user"_s}, {u"time"_s, 1},
	                                  {u"parts"_s, QJsonArray{prompt, pic}}}});
	f.stub.setMessages(b, {QJsonObject{{u"id"_s, u"other"_s}, {u"role"_s, u"user"_s}, {u"time"_s, 2},
	                                  {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Other session"_s}}}}}});
	f.workspace->openSession(b);
	QTRY_COMPARE(f.workspace->currentId(), b);
	f.workspace->openSession(a);
	QTRY_COMPARE(f.workspace->currentId(), a);

	const QString pngBlue = solidPng(QSize(64, 48), Qt::blue);
	const QString pngGreen = solidPng(QSize(64, 48), Qt::green);
	QVERIFY(!pngBlue.isEmpty() && !pngGreen.isEmpty());

	QQmlEngine engine;
	QSignalSpy warnings(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	auto* provider = new CountingChatImageProvider([ws = QPointer<Workspace>(f.workspace.get())](const QString& id) {
		return ws ? ws->session(id) : nullptr;
	});
	engine.addImageProvider(u"chatimage"_s, provider);
	wireImageEvictions(*f.workspace, *provider);
	const auto unwire = qScopeGuard([&] { QObject::disconnect(f.workspace.get(), nullptr, provider->cacheHost(), nullptr); });

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/Main.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.create());
	auto* window = qobject_cast<QQuickWindow*>(created.get());
	QVERIFY(window && QTest::qWaitForWindowExposed(window));
	window->requestActivate();
	QTRY_VERIFY(window->isActive());

	const auto thumb = [&](const QString& sid, const QString& id) {
		return findItem(window->contentItem(), [&](QQuickItem* item) {
			return item->isVisible() && item->property("failureText").isValid() && item->property("sessionId").toString() == sid
			       && engine.toScriptValue(item->property("image")).property(u"id"_s).toString() == id;
		});
	};

	const auto& calls = f.stub.imageRequests;
	QTRY_COMPARE(calls.size(), 1);
	QCOMPARE(provider->providerRequests.load(), 1);
	f.stub.answerImage(calls.last(), pngBlue);
	QTRY_VERIFY(thumb(a, imgId) && thumb(a, imgId)->property("ready").toBool());

	// Switching A -> B -> A must reuse Qt's image cache with zero extra provider requests or RPCs.
	f.workspace->openSession(b);
	QTRY_COMPARE(f.workspace->currentId(), b);
	QTRY_VERIFY(!thumb(a, imgId));
	f.workspace->openSession(a);
	QTRY_COMPARE(f.workspace->currentId(), a);
	QTRY_VERIFY(thumb(a, imgId) && thumb(a, imgId)->property("ready").toBool());
	QCOMPARE(provider->providerRequests.load(), 1);
	QCOMPARE(calls.size(), 1);

	// Explicit cache invalidation must bypass Qt's image cache and reload fresh from the backend.
	emit f.workspace->clearImageCacheRequested();
	QTRY_COMPARE(calls.size(), 2);
	QCOMPARE(provider->providerRequests.load(), 2);
	f.stub.answerImage(calls.last(), pngGreen);
	QTRY_VERIFY(thumb(a, imgId) && thumb(a, imgId)->property("ready").toBool());

	// Dropping and recreating the same session ID creates a new session imageGeneration and reloads fresh.
	QSignalSpy dropped(f.workspace.get(), &Workspace::sessionDropped);
	f.stub.setSession(a, sessionInfoJson(a, {.live = false}));
	f.stub.broadcastSessions();
	QTRY_COMPARE(dropped.size(), 1);
	QVERIFY(!f.workspace->session(a));
	f.stub.add(a, 3);
	f.stub.broadcastSessions();
	f.workspace->openSession(a);
	QTRY_COMPARE(f.workspace->currentId(), a);
	QTRY_COMPARE(calls.size(), 3);
	QCOMPARE(provider->providerRequests.load(), 3);
	f.stub.answerImage(calls.last(), pngGreen);
	QTRY_VERIFY(thumb(a, imgId) && thumb(a, imgId)->property("ready").toBool());
	QVERIFY2(warnings.isEmpty(), "Thumbnail cache test emitted QML warnings");
}

QTEST_MAIN(TestMainWindow)
#include "tst_main_window.moc"
