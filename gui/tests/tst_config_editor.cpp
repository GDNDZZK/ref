#include "workspace/config_editor_controller.h"

#include "coro_test.h"
#include "fake_backend.h"

#include <QHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QMap>
#include <QPointer>
#include <QScopeGuard>
#include <QSignalSpy>
#include <QtTest>
#include <algorithm>
#include <initializer_list>
#include <memory>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;
using namespace refgui;
using namespace refgui::test;
using refgui::client::Backend;

namespace
{

QJsonObject change(const QString& key, const QString& id = {})
{
	QJsonObject mark{{u"path"_s, QJsonArray{key}}, {u"kind"_s, u"set"_s}, {u"blocked"_s, false}};
	if(!id.isEmpty())
	{
		mark.insert(u"id"_s, id);
	}
	return mark;
}

QJsonObject hiddenChange(const QString& id)
{
	auto mark = change({}, id);
	mark.insert(u"path"_s, QJsonArray{});
	mark.insert(u"kind"_s, u"removed"_s);
	return mark;
}

QJsonObject pinAt(const QStringList& path, const QString& id)
{
	auto pin = change({}, id);
	pin.insert(u"path"_s, QJsonArray::fromStringList(path));
	return pin;
}

QJsonObject withKind(QJsonObject pin, const QString& kind)
{
	pin.insert(u"kind"_s, kind);
	return pin;
}

using Editor = workspace::ConfigEditorController;

class StubConfigServer
{
public:
	explicit StubConfigServer(FakeBackend& fake)
		: m_fake(fake)
	{
		m_activeRaw = u"{\n  // user comment\n  \"$name\": \"Work\",\n  \"model\": \"anthropic/claude-sonnet-4\",\n  \"provider\": {\n    \"anthropic\": {\n      \"options\": {\n        \"apiKey\": \"{env:ANTHROPIC_API_KEY}\",\n        \"extraBody\": {\"custom\": 42}\n      }\n    }\n  },\n  \"unknownFutureKey\": {\"keep\": true}\n}\n"_s;
		m_backupRaw = u"{\n  \"$name\": \"Experiment\",\n  \"model\": \"openai/gpt-5\"\n}\n"_s;

		fake.onHello = [this](const QJsonObject& hello) { m_fake.respondHello(hello, proto::ProtocolVersion); };
		fake.onRequest = [this](const QJsonObject& request) { answer(request); };
	}

	QString m_activeRaw;
	QString m_backupRaw;
	QString m_backupFile{u"ref.json.1.bak"_s};
	bool m_hasBackup = true;
	bool m_activeExists = true;
	bool m_backupExternal = false;
	std::optional<QJsonObject> m_activeSubscription;
	std::optional<QJsonObject> m_backupSubscription;
	struct Script
	{
		int generation = 1;
		QString status = u"ready"_s;
		QJsonArray changes;
		QString preview;
		QJsonArray previewChanges;
		std::optional<QJsonArray> savedChanges;
		std::optional<QJsonArray> previewRelease;
		std::optional<QJsonObject> saveReply;
	};
	QHash<QString, Script> m_scripts;
	QString revision(const QString& file) const { return file + u':' + QString::number(m_scripts.value(file).generation); }
	bool m_rejectLoad = false;
	int m_activeCopies = 1;
	bool m_backupExists = true;
	bool m_rejectSave = false;
	bool m_hideEdits = false;
	bool m_rejectPreview = false;
	bool m_holdPreview = false;
	std::optional<QJsonObject> m_heldPreview;
	void releasePreview()
	{
		m_holdPreview = false;
		if(const auto held = std::exchange(m_heldPreview, std::nullopt))
		{
			answer(*held);
		}
	}
	int m_refreshCalls = 0;
	QString m_lastRefreshedFile;
	QStringList m_warnings;
	QStringList m_anthropicVariants;
	QList<QJsonObject> m_requests;
	bool m_holdReload = false;
	std::optional<QJsonObject> m_heldReload;
	bool m_holdConfigAndMcp = false;
	void releaseReload()
	{
		m_holdReload = false;
		const std::optional<QJsonObject> held = std::exchange(m_heldReload, std::nullopt);
		if(held)
		{
			answer(*held);
		}
	}

	QJsonObject snapshot(const QString& file) const { return buildFilesResponse(file); }

private:
	QJsonObject buildFilesResponse(const QString& selected) const
	{
		const QString raw = selected == u"ref.json"_s ? m_activeRaw : m_backupRaw;
		const auto parsedPatcher = workspace::ConfigJsonPatcher::parseJsonc(raw);
		QJsonValue parsedVal = QJsonValue::Null;
		QString parseErr;
		if(parsedPatcher)
		{
			parsedVal = parsedPatcher->root();
		}
		else
		{
			parseErr = parsedPatcher.error().message;
		}

		const auto labelOf = [](const QString& text) -> QString {
			if(const auto p = workspace::ConfigJsonPatcher::parseJsonc(text))
			{
				return p->root().value(u"$name"_s).toString();
			}
			return {};
		};
		QJsonObject activeEntry{
			{u"file"_s, u"ref.json"_s},
			{u"active"_s, true},
			{u"exists"_s, m_activeExists},
			{u"label"_s, m_activeExists ? labelOf(m_activeRaw) : QString()},
			{u"summary"_s, u"1 provider · anthropic/claude-sonnet-4"_s},
			{u"modified_at"_s, 1760000060000LL},
			{u"size"_s, m_activeRaw.size()},
			{u"is_external"_s, false},
		};
		if(m_activeSubscription)
		{
			activeEntry.insert(u"subscription"_s, *m_activeSubscription);
		}
		QJsonArray files;
		for(int i = 0; i < m_activeCopies; ++i)
		{
			files.append(activeEntry);
		}
		if(m_hasBackup)
		{
			QJsonObject backupEntry{
				{u"file"_s, m_backupFile},
				{u"active"_s, false},
				{u"exists"_s, m_backupExists},
				{u"label"_s, labelOf(m_backupRaw)},
				{u"summary"_s, u"openai/gpt-5"_s},
				{u"modified_at"_s, 1760000000000LL},
				{u"size"_s, m_backupRaw.size()},
				{u"is_external"_s, m_backupExternal},
			};
			if(m_backupSubscription)
			{
				backupEntry.insert(u"subscription"_s, *m_backupSubscription);
			}
			files.append(backupEntry);
		}
		QJsonObject res{
			{u"config_dir"_s, u"/tmp/ref-cfg"_s},
			{u"files"_s, files},
			{u"selected_file"_s, selected},
			{u"raw_text"_s, raw},
			{u"parsed"_s, parsedVal},
			{u"env_status"_s, QJsonObject{{u"ANTHROPIC_API_KEY"_s, true}}},
			{u"has_jsonc_override"_s, true},
			{u"project_overrides"_s, QJsonArray{u"/work/.ref/ref.json"_s}},
			{u"warnings"_s, QJsonArray::fromStringList(m_warnings)},
		};
		if(!m_hideEdits && (selected == u"ref.json"_s ? m_activeSubscription.has_value() : m_backupSubscription.has_value()))
		{
			const auto script = m_scripts.value(selected);
			res.insert(u"subscription_edits"_s, QJsonObject{{u"revision"_s, revision(selected)}, {u"status"_s, script.status}, {u"changes"_s, script.changes}});
		}
		if(!parseErr.isEmpty())
		{
			res.insert(u"parse_error"_s, parseErr);
		}
		return res;
	}

	void answer(const QJsonObject& request)
	{
		m_requests.append(request);
		const QString op = request.value(u"op"_s).toString();
		const QString targetFile = request.value(u"file"_s).toString(u"ref.json"_s);
		auto& script = m_scripts[targetFile];
		const auto& previous = targetFile == "ref.json"_L1 ? m_activeSubscription : m_backupSubscription;
		if(previous && (op == "preview_config_reset"_L1 || op == "save_config_file"_L1 || op == "set_config_subscription"_L1)
		   && request.value(u"expected_revision"_s).toString() != revision(targetFile))
		{
			m_fake.fail(request, u"stale"_s, u"config_stale"_s);
			return;
		}
		if(op == u"get_config"_s)
		{
			if(m_holdConfigAndMcp)
			{
				return;
			}
			m_fake.respond(request, {{u"config"_s, QJsonObject{
				{u"default_agent"_s, u"build"_s},
				{u"agents"_s, QJsonArray{QJsonObject{{u"name"_s, u"build"_s}, {u"description"_s, u"Builds"_s}}}},
				{u"models"_s, QJsonArray{QJsonObject{
					{u"provider"_s, u"anthropic"_s},
					{u"provider_name"_s, u"Anthropic"_s},
					{u"id"_s, u"claude-sonnet-4"_s},
					{u"name"_s, u"Claude Sonnet 4"_s},
					{u"variants"_s, QJsonArray::fromStringList(m_anthropicVariants)},
				}}},
			}}});
		}
		else if(op == u"mcp_status"_s)
		{
			if(m_holdConfigAndMcp)
			{
				return;
			}
			m_fake.respond(request, {{u"servers"_s, QJsonArray()}});
		}
		else if(op == u"get_config_files"_s)
		{
			const QString file = request.value(u"file"_s).toString(u"ref.json"_s);
			if(m_rejectLoad || (file != u"ref.json"_s && !(file == m_backupFile && m_hasBackup)))
			{
				m_fake.fail(request, u"Configuration file not found"_s, u"not_found"_s);
				return;
			}
			m_fake.respond(request, buildFilesResponse(file));
		}
		else if(op == u"preview_config_reset"_s)
		{
			if(m_rejectPreview)
			{
				m_fake.fail(request, u"refused"_s, u"invalid_reset"_s);
				return;
			}
			if(m_holdPreview)
			{
				m_heldPreview = request;
				return;
			}
			const auto target = request.value(u"target"_s).toObject();
			auto release = request.value(u"release_ids"_s).toArray();
			for(const auto& mark : std::as_const(script.changes))
			{
				const auto id = mark.toObject().value(u"id"_s);
				if(!release.contains(id) && (target.value(u"kind"_s).toString() == "all"_L1 || target.value(u"ids"_s).toArray().contains(id)))
				{
					release.append(id);
				}
			}
			if(const auto overrideIds = std::exchange(script.previewRelease, std::nullopt))
			{
				release = *overrideIds;
			}
			m_fake.respond(request, {{u"file"_s, targetFile}, {u"revision"_s, revision(targetFile)},
			                         {u"raw_text"_s, script.preview}, {u"release_ids"_s, release},
			                         {u"changes"_s, script.previewChanges}});
		}
		else if(op == u"save_config_file"_s)
		{
			if(const auto result = std::exchange(script.saveReply, std::nullopt))
			{
				m_fake.respond(request, *result);
				return;
			}
			if(m_rejectSave)
			{
				m_fake.fail(request, u"do-not-echo"_s);
				return;
			}
			if(previous)
			{
				QJsonArray retained;
				for(const auto& mark : std::as_const(script.changes))
				{
					if(!request.value(u"release_ids"_s).toArray().contains(mark.toObject().value(u"id"_s)))
					{
						retained.append(mark);
					}
				}
				script.changes = script.savedChanges.value_or(retained);
				script.savedChanges.reset();
				++script.generation;
			}
			const QString file = request.value(u"file"_s).toString();
			const QString content = request.value(u"content"_s).toString();
			if(file == u"ref.json"_s)
			{
				m_activeRaw = content;
				m_activeExists = true;
			}
			else
			{
				m_backupRaw = content;
			}
			m_fake.respond(request, buildFilesResponse(file));
		}
		else if(op == u"create_config_file"_s)
		{
			const bool cloneCurrent = request.value(u"clone_current"_s).toBool();
			const QString label = request.value(u"label"_s).toString();
			const QString requestedFile = request.value(u"file"_s).toString();
			const QJsonValue subVal = request.value(u"subscription"_s);
			QJsonObject obj;
			if(cloneCurrent)
			{
				if(const auto p = workspace::ConfigJsonPatcher::parseJsonc(m_activeRaw))
				{
					obj = p->root();
				}
			}
			if(!label.isEmpty())
			{
				obj.insert(u"$name"_s, label);
			}
			const QString createdRaw = QString::fromUtf8(QJsonDocument(obj).toJson(QJsonDocument::Indented));
			QString selected;
			if(m_activeExists)
			{
				m_backupFile = requestedFile.isEmpty() ? u"ref.json.1.bak"_s : requestedFile;
				m_backupRaw = createdRaw;
				m_hasBackup = true;
				m_backupExternal = false;
				if(subVal.isObject())
				{
					QJsonObject sub = subVal.toObject();
					sub.insert(u"last_checked_at"_s, 1760000100000LL);
					sub.insert(u"last_updated_at"_s, 1760000100000LL);
					m_backupSubscription = sub;
				}
				else
				{
					m_backupSubscription.reset();
				}
				selected = m_backupFile;
			}
			else
			{
				m_activeRaw = createdRaw;
				m_activeExists = true;
				if(subVal.isObject())
				{
					QJsonObject sub = subVal.toObject();
					sub.insert(u"last_checked_at"_s, 1760000100000LL);
					sub.insert(u"last_updated_at"_s, 1760000100000LL);
					m_activeSubscription = sub;
				}
				else
				{
					m_activeSubscription.reset();
				}
				selected = u"ref.json"_s;
			}
			m_scripts[selected] = Script{};
			m_fake.respond(request, buildFilesResponse(selected));
		}
		else if(op == u"set_config_subscription"_s)
		{
			const QString file = request.value(u"file"_s).toString();
			const QJsonValue subVal = request.value(u"subscription"_s);
			std::optional<QJsonObject> nextSub;
			if(subVal.isObject())
			{
				nextSub = subVal.toObject();
				if(previous && previous->value(u"url"_s) != nextSub->value(u"url"_s)
				   && (!script.changes.isEmpty() || script.status == "conflict"_L1))
				{
					m_fake.fail(request, u"conflict"_s, u"config_conflict"_s);
					return;
				}
			}
			++script.generation;
			if(!nextSub)
			{
				script.changes = {};
				script.status = u"ready"_s;
			}
			if(file == u"ref.json"_s)
			{
				m_activeSubscription = nextSub;
			}
			else
			{
				m_backupSubscription = nextSub;
				if(!nextSub && !m_backupExists)
				{
					m_hasBackup = false;
					m_fake.respond(request, buildFilesResponse(u"ref.json"_s));
					return;
				}
			}
			m_fake.respond(request, buildFilesResponse(file));
		}
		else if(op == u"refresh_config_subscription"_s)
		{
			const QString file = request.value(u"file"_s).toString();
			++script.generation;
			++m_refreshCalls;
			m_lastRefreshedFile = file;
			auto& targetSub = (file == u"ref.json"_s) ? m_activeSubscription : m_backupSubscription;
			if(targetSub)
			{
				targetSub->insert(u"last_checked_at"_s, 1760000200000LL);
				targetSub->insert(u"last_updated_at"_s, 1760000200000LL);
			}
			m_fake.respond(request, buildFilesResponse(file));
		}
		else if(op == u"select_config_file"_s)
		{
			std::swap(m_activeRaw, m_backupRaw);
			m_fake.respond(request, buildFilesResponse(u"ref.json"_s));
		}
		else if(op == u"delete_config_file"_s)
		{
			const QString file = request.value(u"file"_s).toString();
			if(file == u"ref.json"_s)
			{
				if(m_hasBackup)
				{
					m_activeRaw = m_backupRaw;
					m_hasBackup = false;
				}
				else
				{
					m_activeRaw = u"{}\n"_s;
					m_activeExists = false;
				}
			}
			else if(file == m_backupFile)
			{
				m_hasBackup = false;
				m_backupExternal = false;
				m_backupSubscription.reset();
			}
			m_fake.respond(request, buildFilesResponse(u"ref.json"_s));
		}
		else if(op == u"reload_config"_s)
		{
			if(m_holdReload)
			{
				m_heldReload = request;
				return;
			}
			m_fake.respond(request, {{u"config"_s, QJsonObject{
				{u"default_agent"_s, u"build"_s},
				{u"agents"_s, QJsonArray()},
				{u"models"_s, QJsonArray()},
			}}, {u"warnings"_s, QJsonArray::fromStringList(m_warnings)}});
		}
	}

	FakeBackend& m_fake;
};

struct EditorFixture
{
	FakeBackend fake;
	StubConfigServer stub{fake};
	workspace::Connection connection{Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s};
	workspace::BackendConfig backendConfig{connection};
	workspace::ConfigEditorController editor{connection, backendConfig};

	EditorFixture()
	{
		backendConfig.setCwd(u"/work"_s);
		connection.start();
	}
};

struct ResetFixture : EditorFixture
{
	const QString file = u"ref.json"_s;
	StubConfigServer::Script& script = stub.m_scripts[file];
	QJsonArray prior;

	// Hundreds of rows share these RPCs. Wake on completion, not QTRY's 50 ms polling step.
	bool waitForReply()
	{
		if(!editor.isLoading() && !editor.isSaving())
		{
			return true;
		}
		QSignalSpy changed(&editor, &Editor::busyStateChanged);
		return changed.wait(AwaitTimeout) && !editor.isLoading() && !editor.isSaving();
	}

	void load(const QString& raw, const QJsonArray& marks, bool local = false)
	{
		if(!connection.isConnected())
		{
			QSignalSpy connected(&connection, &workspace::Connection::connected);
			QVERIFY(connected.wait(AwaitTimeout));
		}
		QVERIFY(connection.isConnected());
		if(!local)
		{
			stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}, {u"interval_minutes"_s, 120}};
		}
		stub.m_activeRaw = raw;
		script.changes = marks;
		editor.open();
		QVERIFY(waitForReply());
		QVERIFY(editor.canEdit() && !editor.isLoading());
		QVERIFY(editor.setMode(u"json"_s));
	}

	QVariantMap pick(const QString& id) const
	{
		const auto rows = editor.subscriptionChanges();
		for(const auto& row : rows)
		{
			const auto target = row.toMap().value(u"target"_s).toMap();
			if(target.value(u"ids"_s).toStringList().contains(id))
			{
				return target;
			}
		}
		return {};
	}

	QVariantMap exact(const QStringList& path) const { return editor.resetTarget({QVariant(path)}); }

	void barrier()
	{
		const auto response = refgui::test::await(connection.backend().client().getConfigFiles(file, std::nullopt));
		QVERIFY(response && *response);
	}

	qsizetype calls(const QString& op) const
	{
		const auto& requests = fake.requests();
		return std::count_if(requests.cbegin(), requests.cend(), [&](const auto& r) {
			return r.value(u"op"_s).toString() == op;
		});
	}

	void checkTarget(const QVariantMap& target, const QStringList& ids, const QVariantList& paths = {}) const
	{
		QCOMPARE(target.value(u"ids"_s).toStringList(), ids);
		QCOMPARE(target.value(u"draftPaths"_s).toList(), paths);
	}

	// A wrong review must fail an assertion, not time out waiting for !busy.
	void send(const QVariantMap& target, const QJsonArray& release, bool all = false)
	{
		QVERIFY(all || target.value(u"available"_s).toBool());
		const auto count = stub.m_requests.size();
		const auto draft = editor.rawText();
		script.previewRelease = release;
		editor.resetOverrides(target, all);
		QVERIFY(waitForReply());
		QCOMPARE(stub.m_requests.size(), count + 1);
		QVERIFY(!editor.isLoading());
		const auto request = stub.m_requests.last();
		QCOMPARE(request.value(u"op"_s).toString(), u"preview_config_reset"_s);
		QCOMPARE(request.value(u"file"_s).toString(), file);
		QCOMPARE(request.value(u"expected_revision"_s).toString(), stub.revision(file));
		QCOMPARE(request.value(u"content"_s).toString(), draft);
		QVERIFY(request.contains(u"release_ids"_s) && request.value(u"release_ids"_s).isArray());
		QCOMPARE(request.value(u"release_ids"_s).toArray(), prior);
		const auto sent = request.value(u"target"_s).toObject();
		QCOMPARE(sent.value(u"kind"_s).toString(), all ? u"all"_s : u"items"_s);
		if(!all)
		{
			QVERIFY(sent.contains(u"ids"_s) && sent.value(u"ids"_s).isArray());
			QVERIFY(sent.contains(u"draft_paths"_s) && sent.value(u"draft_paths"_s).isArray());
			QCOMPARE(sent.value(u"ids"_s).toArray(), QJsonArray::fromStringList(target.value(u"ids"_s).toStringList()));
			QJsonArray paths;
			for(const auto& path : target.value(u"draftPaths"_s).toList())
			{
				paths.append(QJsonArray::fromStringList(path.toStringList()));
			}
			QCOMPARE(sent.value(u"draft_paths"_s).toArray(), paths);
		}
	}

	void saveDraft()
	{
		if(!editor.isDirty())
		{
			editor.setRawText(editor.rawText() + u'\n');
		}
		const auto count = stub.m_requests.size();
		QSignalSpy saved(&editor, &workspace::ConfigEditorController::saved);
		QSignalSpy failed(&editor, &workspace::ConfigEditorController::saveFailed);
		// Probe the outgoing ledger without assuming an unresolved candidate can be saved.
		stub.m_rejectSave = script.status == "conflict"_L1;
		editor.save();
		QVERIFY(waitForReply());
		QCOMPARE(stub.m_requests.size(), count + 1);
		QCOMPARE(saved.size() + failed.size(), 1);
		QCOMPARE(saved.size(), stub.m_rejectSave ? 0 : 1);
		const auto request = stub.m_requests.last();
		QCOMPARE(request.value(u"op"_s).toString(), u"save_config_file"_s);
		QCOMPARE(request.contains(u"release_ids"_s), !prior.isEmpty());
		QCOMPARE(request.value(u"release_ids"_s).toArray(), prior);
	}

	void reject(const QVariantMap& target, const QJsonArray& release, bool all = false, bool save = true)
	{
		const auto draft = editor.rawText();
		const auto marks = editor.subscriptionChanges();
		const auto version = editor.draftSerial();
		const bool undo = editor.canUndoReset(), redo = editor.canRedoReset();
		editor.setDraftSelection(1, 2);
		QSignalSpy replaced(&editor, &workspace::ConfigEditorController::draftReplaced);
		send(target, release, all);
		QVERIFY(!editor.errorText().isEmpty() && editor.resetReview().isEmpty() && !editor.isBusy());
		QVERIFY(editor.canEdit() && replaced.isEmpty());
		QCOMPARE(editor.rawText(), draft);
		QCOMPARE(editor.subscriptionChanges(), marks);
		QCOMPARE(editor.draftSerial(), version);
		QCOMPARE(editor.canUndoReset(), undo);
		QCOMPARE(editor.canRedoReset(), redo);
		if(save)
		{
			editor.setRawText(draft + u'\n');
			saveDraft();
		}
	}

	void adopt(const QVariantMap& target, const QJsonArray& release, int extras = 0, int hidden = 0)
	{
		const auto draft = editor.rawText();
		const auto marks = editor.subscriptionChanges();
		const auto version = editor.draftSerial();
		const auto count = stub.m_requests.size();
		QSignalSpy replaced(&editor, &workspace::ConfigEditorController::draftReplaced);
		send(target, release);
		if(extras)
		{
			const auto review = editor.resetReview();
			QCOMPARE(review.size(), 3);
			QCOMPARE(review.value(u"count"_s).toInt(), extras);
			QCOMPARE(review.value(u"hiddenCount"_s).toInt(), hidden);
			const auto stale = review.value(u"ticket"_s).toString();
			QVERIFY(!stale.isEmpty() && editor.isBusy());
			QCOMPARE(editor.rawText(), draft);
			QCOMPARE(editor.subscriptionChanges(), marks);
			QCOMPARE(editor.draftSerial(), version);
			editor.resolveResetReview(stale, false);
			QVERIFY(!editor.isBusy() && replaced.isEmpty());
			QCOMPARE(editor.rawText(), draft);
			QCOMPARE(editor.subscriptionChanges(), marks);
			send(target, release);
			const auto ticket = editor.resetReview().value(u"ticket"_s).toString();
			QVERIFY(!ticket.isEmpty() && ticket != stale);
			editor.resolveResetReview(stale, true);
			QVERIFY(replaced.isEmpty() && editor.draftSerial() == version);
			editor.resolveResetReview(ticket, true);
			editor.resolveResetReview(ticket, true);
		}
		QCOMPARE(stub.m_requests.size(), count + (extras ? 2 : 1));
		QCOMPARE(replaced.size(), 1);
		QVERIFY(!editor.isBusy() && editor.canUndoReset());
		QCOMPARE(editor.rawText(), script.preview);
		prior = release;
	}
};

void scenarios(std::initializer_list<const char*> names)
{
	QTest::addColumn<QString>("scenario");
	for(const auto* name : names)
	{
		QTest::newRow(name) << QString::fromLatin1(name);
	}
}

struct DispatchFixture : ResetFixture
{
	const QString base = uR"({"n":2,"y":2,"x":1})"_s;
	const QString edited = uR"({"n":1,"y":2,"x":9})"_s;
	const QString write = u"save_config_file"_s;
	const QString preview = u"preview_config_reset"_s;
	QSignalSpy saved{&editor, &Editor::saved};
	QSignalSpy failed{&editor, &Editor::saveFailed};
	QSignalSpy toast{&editor, &Editor::toastRequested};

	void prepare(bool error, bool equal = false)
	{
		const auto y = change(u"y"_s, u"Y"_s);
		load(base, {change(u"n"_s, u"N"_s), y});
		script.preview = equal ? base : edited;
		script.previewChanges = {y};
		if(!equal)
		{
			editor.setRawText(uR"({"n":2,"y":2,"x":9})"_s);
			script.previewChanges.append(change(u"x"_s));
		}
		adopt(pick(u"N"_s), {u"N"_s});
		if(error)
		{
			script.preview = uR"({"n":1,"y":1,"x":1})"_s;
			script.previewChanges = {};
			reject(pick(u"Y"_s), {u"N"_s, u"Y"_s}, false, false);
		}
		checkTarget(pick(u"Y"_s), {u"Y"_s});
		QVERIFY(editor.isDirty() && editor.canEdit() && editor.parseError().isEmpty() && !editor.isBusy());
	}
};

struct EvidenceFixture : ResetFixture
{
	const QJsonObject h = hiddenChange(u"H"_s);
	const QJsonObject k = hiddenChange(u"K"_s);
	const QJsonObject y = change(u"y"_s, u"Y"_s);
	const QJsonObject x = change(u"x"_s, u"H"_s);
	const QStringList model{u"provider"_s, u"p"_s, u"models"_s, u"m"_s};
	const QStringList root = model + QStringList{u"reasoning"_s};
	const QJsonObject a = pinAt(root + QStringList{u"a"_s}, u"A"_s);
	const QJsonObject b = pinAt(root + QStringList{u"b"_s}, u"B"_s);

	QString shell(const QString& fields, const QString& extra = {}) const
	{
		return uR"({"provider":{"p":{"models":{"m":{%1}}}}%2})"_s.arg(fields, extra);
	}

	void reveal(const QString& value)
	{
		load(uR"({"y":2})"_s, {h, k, y});
		editor.setRawText(uR"({"x":%1,"y":2})"_s.arg(value));
		script.preview = uR"({"x":%1,"y":1})"_s.arg(value);
		script.previewChanges = {x, k};
		adopt(pick(u"Y"_s), {u"Y"_s});
	}

	void releaseA()
	{
		script.preview = shell(uR"("reasoning":{"a":1,"b":2})"_s);
		script.previewChanges = {h, b};
		checkTarget(pick(u"A"_s), {u"A"_s});
		adopt(pick(u"A"_s), {u"A"_s});
	}

	void receipt(const QJsonArray& changes, bool accept, bool same = false)
	{
		if(!editor.isDirty())
		{
			editor.setRawText(editor.rawText() + u'\n');
		}
		const auto draft = editor.rawText();
		const auto marks = editor.subscriptionChanges();
		const bool undo = editor.canUndoReset(), redo = editor.canRedoReset();
		const auto raw = stub.m_activeRaw;
		const auto savedMarks = script.changes;
		const auto status = script.status;
		const int generation = script.generation;
		if(!same)
		{
			stub.m_activeRaw = draft;
			++script.generation;
		}
		script.changes = changes;
		script.status = u"ready"_s;
		script.saveReply = stub.snapshot(file);
		script.changes = savedMarks;
		script.status = status;
		script.generation = generation;
		stub.m_activeRaw = raw;
		QSignalSpy saved(&editor, &Editor::saved);
		QSignalSpy failed(&editor, &Editor::saveFailed);
		QSignalSpy toast(&editor, &Editor::toastRequested);
		QSignalSpy replaced(&editor, &Editor::draftReplaced);
		const auto count = fake.requests().size();
		editor.save();
		QVERIFY(waitForReply());
		QCOMPARE(fake.requests().size(), count + 1);
		QVERIFY(!editor.isLoading());
		QCOMPARE(saved.size() + failed.size(), 1);
		QCOMPARE(calls(u"save_config_file"_s), 1);
		const auto request = fake.requests().last();
		QCOMPARE(request.value(u"op"_s).toString(), u"save_config_file"_s);
		QCOMPARE(request.value(u"file"_s).toString(), file);
		QCOMPARE(request.value(u"content"_s).toString(), draft);
		QCOMPARE(request.value(u"expected_revision"_s).toString(), stub.revision(file));
		QCOMPARE(request.contains(u"release_ids"_s), !prior.isEmpty());
		QCOMPARE(request.value(u"release_ids"_s).toArray(), prior);
		QCOMPARE(saved.size(), int(accept));
		QCOMPARE(editor.canEdit(), accept);
		QCOMPARE(editor.isDirty(), !accept);
		QVERIFY(!editor.isBusy() && replaced.isEmpty());
		if(accept)
		{
			QVERIFY(!editor.canUndoReset() && !editor.canRedoReset());
			return;
		}
		QVERIFY(toast.isEmpty() && !editor.errorText().isEmpty());
		QCOMPARE(editor.rawText(), draft);
		QCOMPARE(editor.subscriptionChanges(), marks);
		QCOMPARE(editor.canUndoReset(), undo);
		QCOMPARE(editor.canRedoReset(), redo);
		QCOMPARE(failed.size(), 1);
		QVERIFY(editor.resetReview().isEmpty());
		barrier();
		QCOMPARE(fake.requests().size(), count + 2);
		QVERIFY(saved.isEmpty() && toast.isEmpty() && replaced.isEmpty());
		editor.discard();
		QVERIFY(!editor.canEdit());
		editor.open();
		QVERIFY(waitForReply());
		QVERIFY(editor.canEdit() && !editor.isBusy());
		QCOMPARE(fake.requests().size(), count + 3);
		QCOMPARE(fake.requests().last().value(u"op"_s).toString(), u"get_config_files"_s);
		QCOMPARE(calls(u"save_config_file"_s), 1);
		QCOMPARE(failed.size(), 1);
	}
};

// Body scenarios: new = accepted by the previous gate, old = already refused,
// ok = adoption/control. The IDs and cumulative release order are test inputs.
struct BodyFixture : EvidenceFixture
{
	const QString previewOp = u"preview_config_reset"_s;
	const QString saveOp = u"save_config_file"_s;
	const QJsonObject spawn = withKind(pinAt({u"agent"_s, u"a"_s, u"can_spawn"_s}, u"A"_s), u"added"_s);

	// Count arrivals, not calls to answer() (a held request enters it twice). This
	// direct read orders the socket without installing a new editor baseline.
	void checkPreviewArrival(qsizetype before, qsizetype previews, qsizetype saves, qsizetype expected)
	{
		QVERIFY(!editor.isBusy() && editor.resetReview().isEmpty() && !stub.m_heldPreview);
		const auto raw = editor.rawText();
		const auto marks = editor.subscriptionChanges();
		const auto version = editor.draftSerial();
		const auto revision = editor.revision();
		const bool editable = editor.canEdit();
		const bool undo = editor.canUndoReset(), redo = editor.canRedoReset(), dirty = editor.isDirty();
		barrier();
		const auto& requests = fake.requests();
		QCOMPARE(requests.size(), before + expected + 1);
		QCOMPARE(calls(previewOp), previews + expected);
		QCOMPARE(calls(saveOp), saves);
		for(qsizetype i = before; i < before + expected; ++i)
		{
			const auto& request = requests.at(i);
			QCOMPARE(request.value(u"op"_s).toString(), previewOp);
			QCOMPARE(request.value(u"file"_s).toString(), file);
			QCOMPARE(request.value(u"expected_revision"_s).toString(), stub.revision(file));
		}
		const auto& read = requests.last();
		QCOMPARE(read.value(u"op"_s).toString(), u"get_config_files"_s);
		QCOMPARE(read.value(u"file"_s).toString(), file);
		QVERIFY(!read.contains(u"cwd"_s));
		QVERIFY(!editor.isBusy() && editor.resetReview().isEmpty());
		QCOMPARE(editor.rawText(), raw);
		QCOMPARE(editor.subscriptionChanges(), marks);
		QCOMPARE(editor.draftSerial(), version);
		QCOMPARE(editor.revision(), revision);
		QCOMPARE(editor.canUndoReset(), undo);
		QCOMPARE(editor.canRedoReset(), redo);
		QCOMPARE(editor.isDirty(), dirty);
		QCOMPARE(editor.canEdit(), editable);
	}

	void review(const QVariantMap& target, const QJsonArray& ids, bool accept, int extras = 0, int hidden = 0)
	{
		const auto count = fake.requests().size();
		const auto previews = calls(previewOp);
		const auto saves = calls(saveOp);
		if(accept)
			adopt(target, ids, extras, hidden);
		else
			reject(target, ids, false, false);
		QCOMPARE(calls(previewOp), previews + (extras ? 2 : 1));
		QCOMPARE(fake.requests().size(), count + (extras ? 2 : 1));
		QCOMPARE(calls(saveOp), 0);
		checkPreviewArrival(count, previews, saves, extras ? 2 : 1);
	}

	void selectId(const QString& id, const QJsonArray& ids, bool accept = true, int extras = 0, int hidden = 0)
	{
		const auto target = pick(id);
		checkTarget(target, {id});
		review(target, ids, accept, extras, hidden);
	}

	void selectDraft(const QStringList& path, const QJsonArray& ids, bool accept)
	{
		const auto target = exact(path);
		checkTarget(target, {}, {QVariant(path)});
		review(target, ids, accept);
	}

	void question(const QJsonArray& ids, bool accept)
	{
		const auto target = pick(u"A"_s);
		checkTarget(target, {u"A"_s});
		const auto count = fake.requests().size();
		const auto previews = calls(previewOp), saves = calls(saveOp);
		const auto text = editor.rawText();
		const auto marks = editor.subscriptionChanges();
		QSignalSpy replaced(&editor, &Editor::draftReplaced);
		send(target, ids);
		const auto prompt = editor.resetReview();
		QCOMPARE(prompt.size(), 3);
		QCOMPARE(prompt.value(u"count"_s).toInt(), 1);
		QCOMPARE(prompt.value(u"hiddenCount"_s).toInt(), 1);
		const auto ticket = prompt.value(u"ticket"_s).toString();
		QVERIFY(!ticket.isEmpty() && editor.isBusy() && replaced.isEmpty());
		QCOMPARE(editor.rawText(), text);
		QCOMPARE(editor.subscriptionChanges(), marks);
		editor.resolveResetReview(ticket, accept);
		editor.resolveResetReview(ticket, true);
		QCOMPARE(replaced.size(), int(accept));
		QVERIFY(!editor.isBusy() && editor.resetReview().isEmpty());
		QCOMPARE(fake.requests().size(), count + 1);
		if(accept)
		{
			QCOMPARE(editor.rawText(), script.preview);
			prior = ids;
		}
		else
		{
			QCOMPARE(editor.rawText(), text);
			QCOMPARE(editor.subscriptionChanges(), marks);
		}
		checkPreviewArrival(count, previews, saves, 1);
		QCOMPARE(replaced.size(), int(accept));
	}
};

struct SaveRefusalFixture : ResetFixture
{
	QSignalSpy saved{&editor, &workspace::ConfigEditorController::saved};
	QSignalSpy failed{&editor, &workspace::ConfigEditorController::saveFailed};
	QSignalSpy toast{&editor, &workspace::ConfigEditorController::toastRequested};
	QString draft;
	QVariantList marks;

	void prepare(bool local)
	{
		load(uR"({"x":1})"_s, {change(u"x"_s, u"X"_s)}, local);
		if(!local)
		{
			// Equal-text reset: the release and its undo step must survive a refusal.
			script.preview = stub.m_activeRaw;
			adopt(pick(u"X"_s), {u"X"_s});
		}
		draft = uR"({"x":0.10000000000000001})"_s;
		if(local)
		{
			draft += u'\n';
		}
		editor.setRawText(draft);
		marks = editor.subscriptionChanges();
		QVERIFY(editor.isDirty() && editor.canEdit() && !editor.isBusy());
		QCOMPARE(editor.canUndoReset(), !local);
	}

	void checkWrite(const QJsonObject& request, const QString& content) const
	{
		QVERIFY(request.value(u"op"_s).toString() == "save_config_file"_L1);
		QVERIFY(request.value(u"file"_s).toString() == file);
		QVERIFY(request.value(u"content"_s).toString() == content);
		QCOMPARE(request.contains(u"release_ids"_s), !prior.isEmpty());
		QVERIFY(request.value(u"release_ids"_s).toArray() == prior);
		QCOMPARE(request.contains(u"expected_revision"_s), !prior.isEmpty());
		if(!prior.isEmpty())
		{
			QVERIFY(request.value(u"expected_revision"_s).toString() == "ref.json:1"_L1);
		}
	}

	void checkRefusal() const
	{
		QCOMPARE(failed.size(), 1);
		QVERIFY(saved.isEmpty() && toast.isEmpty());
		QVERIFY(editor.isDirty() && !editor.isBusy());
		QVERIFY(editor.rawText() == draft && editor.subscriptionChanges() == marks);
		QCOMPARE(editor.canUndoReset(), !prior.isEmpty());
		QVERIFY(!editor.canRedoReset());
		QVERIFY(!editor.errorText().contains(u"do-not-echo"_s));
	}

	void lockAndDiscard(bool local)
	{
		prepare(local);
		const auto count = fake.requests().size();
		const auto answer = fake.onRequest;
		const auto restore = qScopeGuard([&] { fake.onRequest = answer; });
		fake.onRequest = [&](const QJsonObject& request) {
			if(request.value(u"op"_s).toString() == "save_config_file"_L1)
				fake.fail(request, u"do-not-echo"_s, u"config_unavailable"_s);
			else
				answer(request);
		};
		editor.save();
		QVERIFY(waitForReply());
		QVERIFY(failed.size() == 1);
		QVERIFY(fake.requests().size() == count + 1);
		checkWrite(fake.requests().last(), draft);
		checkRefusal();
		QVERIFY(!editor.canEdit());
		editor.save();
		QVERIFY(failed.size() == 2 && !editor.isBusy());
		editor.discard();
		QVERIFY(!editor.isDirty() && !editor.canEdit() && editor.rawText() == stub.m_activeRaw);
		QVERIFY(!editor.canUndoReset() && !editor.canRedoReset());
		QVERIFY(fake.requests().size() == count + 1);
	}

	void probeRead(bool local, const QString& scenario)
	{
		lockAndDiscard(local);
		const auto count = fake.requests().size();
		const auto a = editor.rawText();
		stub.m_activeRaw = uR"({"x":2})"_s;
		++script.generation;
		script.changes = {};
		const bool named = scenario == "named"_L1;
		const auto target = named ? stub.m_backupFile : file;
		const auto fresh = stub.snapshot(target);
		auto invalid = fresh;
		invalid.insert(u"warnings"_s, QJsonArray{u"read-marker"_s});
		const auto answer = fake.onRequest;
		const auto restore = qScopeGuard([&] { fake.onRequest = answer; });
		fake.onRequest = [&](const QJsonObject& request) {
			if(request.value(u"op"_s).toString() != "get_config_files"_L1) answer(request);
		};
		const auto retry = [&] {
			if(named) editor.loadFile(target);
			else editor.reloadFromDisk();
		};
		retry();
		QTRY_VERIFY(fake.requests().size() == count + 1);
		const auto read = fake.requests().last();
		QVERIFY(read.value(u"op"_s).toString() == "get_config_files"_L1);
		QVERIFY(named ? read.value(u"file"_s).toString() == target : !read.contains(u"file"_s));
		QJsonObject frame{{u"kind"_s, u"response"_s}, {u"id"_s, read.value(u"id"_s)}, {u"ok"_s, true}};
		if(scenario == "named"_L1) frame.insert(u"error"_s, u"read-marker"_s);
		else if(scenario == "array"_L1) invalid.insert(u"parsed"_s, QJsonArray{});
		else if(scenario == "scalar"_L1) invalid.insert(u"parsed"_s, 1);
		else if(scenario == "missing-parsed"_L1)
		{
			invalid.remove(u"parsed"_s);
			invalid.insert(u"parse_error"_s, u"syntax"_s);
		}
		else if(scenario == "null"_L1) invalid.insert(u"parsed"_s, QJsonValue::Null);
		else if(scenario == "contradiction"_L1) invalid.insert(u"parse_error"_s, u"syntax"_s);
		else if(scenario == "inactive"_L1 || scenario == "missing"_L1 || scenario == "duplicate"_L1)
		{
			auto rows = invalid.value(u"files"_s).toArray();
			if(scenario == "missing"_L1) rows.removeFirst();
			else if(scenario == "duplicate"_L1) rows.append(rows.at(0));
			else
			{
				for(qsizetype i = 0; i < rows.size(); ++i)
				{
					auto row = rows.at(i).toObject();
					row.insert(u"active"_s, i != 0);
					rows.replace(i, row);
				}
			}
			invalid.insert(u"files"_s, rows);
		}
		else frame.insert(scenario, u""_s);
		frame.insert(u"result"_s, invalid);
		fake.onRequest = answer;
		fake.send(frame);
		QVERIFY(waitForReply());
		QVERIFY(!editor.isBusy());
		QVERIFY(!editor.canEdit() && !editor.errorText().isEmpty() && editor.rawText() == a);
		fake.respond(read, fresh);
		barrier(); // one extra, explicit Get, not an editor read
		QVERIFY(fake.requests().size() == count + 2);
		QVERIFY(editor.rawText() == a && editor.selectedFile() == file && !editor.canEdit());
		QVERIFY(editor.warnings().isEmpty() && toast.isEmpty() && saved.isEmpty());
		retry();
		QVERIFY(waitForReply());
		QVERIFY(editor.canEdit() && !editor.isBusy());
		QVERIFY(fake.requests().size() == count + 3);
		const auto again = fake.requests().last();
		QVERIFY(again.value(u"op"_s).toString() == "get_config_files"_L1);
		QVERIFY(named ? again.value(u"file"_s).toString() == target : !again.contains(u"file"_s));
		QVERIFY(again.value(u"id"_s) != read.value(u"id"_s));
		QVERIFY(editor.rawText() == fresh.value(u"raw_text"_s).toString() && editor.selectedFile() == target);
		QVERIFY(!editor.isDirty() && editor.errorText().isEmpty());
		QVERIFY(!editor.canUndoReset() && !editor.canRedoReset());
		QVERIFY(editor.setMode(u"json"_s));
		const auto c = u"{\"x\":3}\n"_s;
		editor.setRawText(c);
		if(!local && !named) script.savedChanges = QJsonArray{change(u"x"_s, u"new"_s)};
		editor.save();
		QVERIFY(waitForReply());
		QVERIFY(saved.size() == 1);
		barrier();
		QVERIFY(fake.requests().size() == count + 5 && failed.size() == 2 && toast.size() == 1);
		const auto write = fake.requests().at(count + 3);
		QVERIFY(write.value(u"op"_s).toString() == "save_config_file"_L1 && write.value(u"file"_s).toString() == target);
		QVERIFY(write.value(u"content"_s).toString() == c && !write.contains(u"release_ids"_s));
		QVERIFY(local || named ? !write.contains(u"expected_revision"_s) : write.value(u"expected_revision"_s).toString() == "ref.json:2"_L1);
	}
};

} // namespace

class TestConfigEditor : public QObject
{
	Q_OBJECT

private slots:
	void draftAliasReleaseScope_data()
	{
		QTest::addColumn<QString>("scenario");
		for(const char* name : {"restored", "unchanged", "spawn", "mode", "disable", "different-parent", "other",
		                        "empty", "null", "array", "prior", "legal", "missing", "object", "missing-parent", "rules"})
		{
			QTest::newRow(name) << QString::fromLatin1(name);
		}
	}

	void draftAliasReleaseScope()
	{
		QFETCH(QString, scenario);
		ResetFixture f;
		const auto root = scenario == "mode"_L1 || scenario == "other"_L1 ? scenario : u"agent"_s;
		const auto name = scenario == "empty"_L1 ? u""_s : scenario == "restored"_L1 ? u"a"_s : u"a./b"_s;
		const auto key = scenario == "spawn"_L1 || scenario == "disable"_L1 ? scenario : u"can_spawn"_s;
		const auto old = scenario == "array"_L1 ? u"[]"_s : scenario == "null"_L1 ? u"null"_s : u"true"_s;
		const auto raw = uR"({"%1":{"%2":{"%3":%4}}})"_s;
		QStringList path{root, name, key};
		auto saved = raw.arg(root, name, key, old);
		auto draft = raw.arg(root, name, key, u"false"_s);
		const bool missing = scenario == "missing"_L1;
		const bool object = scenario == "object"_L1 || scenario == "missing-parent"_L1;
		if(missing)
		{
			saved = uR"({"agent":{"a./b":{}}})"_s;
		}
		if(object || scenario == "rules"_L1)
		{
			path = QStringList{object ? u"obj"_s : u"permission"_s};
			saved = scenario == "missing-parent"_L1 ? u"{}"_s : uR"({"%1":{}})"_s.arg(path.first());
			draft = uR"({"%1":3})"_s.arg(path.first());
		}
		QJsonArray marks{hiddenChange(u"H"_s)};
		if(scenario == "different-parent"_L1)
		{
			for(auto* text : {&saved, &draft})
			{
				text->replace(uR"("a./b":)"_s, uR"("b":{"can_spawn":true},"a./b":)"_s);
			}
			marks.append(pinAt({root, u"b"_s, key}, u"B"_s));
		}
		if(scenario == "prior"_L1)
		{
			marks.append(change(u"y"_s, u"Y"_s));
			f.load(uR"({"y":2,)"_s + saved.mid(1), marks);
			f.script.preview = saved;
			f.script.previewChanges = {hiddenChange(u"H"_s)};
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
		}
		else
		{
			f.load(saved, marks);
		}
		f.editor.setRawText(draft);
		const auto target = f.exact(path);
		QCOMPARE(target.value(u"draftPaths"_s).toList(), QVariantList{QVariant(path)});
		f.script.preview = saved;
		if(scenario == "restored"_L1)
		{
			f.script.preview = uR"({"agent":{"a":{"can_spawn":true,"permission":{"*":"ask"}}}})"_s;
		}
		if(scenario == "legal"_L1)
		{
			f.script.previewChanges = marks;
			f.adopt(target, {});
			return;
		}
		if(missing || object)
		{
			f.script.preview = missing ? uR"({"agent":{"a./b":{"spawn":true}}})"_s : uR"({"obj":{"key":true}})"_s;
			f.adopt(target, {u"H"_s}, 1, 1);
			f.saveDraft();
			return;
		}
		auto release = f.prior;
		release.append(u"H"_s);
		f.script.previewChanges = {};
		f.reject(target, release);
	}

	void reverseAliasSiblings_data()
	{
		QTest::addColumn<QString>("scenario");
		for(const char* name : {"one", "many", "other", "two-roots", "miss", "deep", "whole", "closed-roots",
		                        "no-put", "no-put-over", "known-sibling", "known-hidden"})
		{
			QTest::newRow(name) << QString::fromLatin1(name);
		}
	}

	void reverseAliasSiblings()
	{
		QFETCH(QString, scenario);
		ResetFixture f;
		const auto shell = uR"({"n":2,"provider":{"p":{"models":{"m":{"reasoning":{%1}}}}}})"_s;
		const QStringList root{u"provider"_s, u"p"_s, u"models"_s, u"m"_s, u"reasoning"_s};
		const auto leaf = root + QStringList{u"a"_s};
		QJsonArray marks{hiddenChange(u"H"_s), hiddenChange(u"K"_s)};
		if(scenario == "closed-roots"_L1)
		{
			f.load(uR"({"mcp":null,"agent":false,"mode":[],"provider":{}})"_s,
			       {marks.at(0), marks.at(1), change(u"provider"_s, u"P"_s)});
			f.script.preview = f.stub.m_activeRaw;
			f.reject(f.pick(u"H"_s), {u"H"_s, u"K"_s});
			return;
		}
		if(scenario.startsWith(u"no-put"_s))
		{
			// With no Put, a retained sibling rules out the root but not a matching suffix.
			// Conversely, a whole reverse slot cannot double as an open subtree.
			const bool over = scenario == "no-put-over"_L1;
			marks.append(hiddenChange(u"J"_s));
			marks.append(change(u"y"_s, u"Y"_s));
			f.load(uR"({"y":2})"_s, marks);
			const auto raw = uR"({"y":%1,"provider":{"p":{"models":{"m":{"reasoning":%2}}}}})"_s;
			const auto value = over ? u"3"_s : uR"({"a":3,"b":3})"_s;
			f.editor.setRawText(raw.arg(u"2"_s, value));
			f.script.preview = raw.arg(u"1"_s, value);
			const auto b = pinAt(root + QStringList{u"b"_s}, u"J"_s);
			f.script.previewChanges = {marks.at(0), pinAt(over ? root : leaf, u"K"_s), over ? hiddenChange(u"J"_s) : b};
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
			if(over)
			{
				f.script.previewChanges = {};
				f.script.savedChanges = QJsonArray{marks.at(0), pinAt(root, u"K"_s), hiddenChange(u"J"_s)};
				f.reject(f.pick(u"H"_s), {u"Y"_s, u"H"_s, u"K"_s, u"J"_s});
			}
			else
			{
				f.script.previewChanges = {b};
				f.adopt(f.pick(u"H"_s), {u"Y"_s, u"H"_s, u"K"_s}, 1, 0);
				f.script.savedChanges = QJsonArray{b};
				f.saveDraft();
			}
			return;
		}
		marks.append(pinAt(scenario == "whole"_L1 ? root : leaf, u"A"_s));
		QJsonArray release{u"H"_s, u"K"_s, u"A"_s};
		auto saved = shell.arg(uR"("a":2)"_s);
		if(scenario == "other"_L1)
		{
			marks.append(change(u"n"_s, u"N"_s));
			release.append(u"N"_s);
		}
		if(scenario == "two-roots"_L1)
		{
			saved.insert(1, uR"("agent":{"a":{"spawn":false}},)"_s);
			marks.append(pinAt({u"agent"_s, u"a"_s, u"spawn"_s}, u"S"_s));
			release.append(u"S"_s);
		}
		if(scenario == "miss"_L1)
		{
			saved.replace(uR"("a":2)"_s, uR"("a":2,"b":3)"_s);
			marks.append(pinAt(root + QStringList{u"b"_s}, u"B"_s));
		}
		const bool many = scenario == "many"_L1;
		if(many)
		{
			marks.append(hiddenChange(u"J"_s));
			release.append(u"J"_s);
		}
		if(scenario.startsWith(u"known-"_s))
		{
			marks.append(change(u"y"_s, u"Y"_s));
			saved.insert(1, uR"("y":2,)"_s);
			f.load(saved, marks);
			auto draft = shell.arg(uR"("a":2,"k":3)"_s);
			draft.insert(1, uR"("y":2,)"_s);
			f.editor.setRawText(draft);
			f.script.preview = draft.replace(uR"("y":2)"_s, uR"("y":1)"_s);
			f.script.previewChanges = {marks.at(0), pinAt(root + QStringList{u"k"_s}, u"K"_s), marks.at(2)};
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
			const bool hide = scenario == "known-hidden"_L1;
			if(hide)
			{
				f.editor.discard();
				f.prior = {};
			}
			else
			{
				release.prepend(u"Y"_s);
			}
			f.script.previewChanges = hide ? QJsonArray{marks.at(3)} : QJsonArray{};
			f.script.preview = shell.arg(uR"("a":1,"k":1)"_s);
			f.script.preview.insert(1, hide ? uR"("y":2,)"_s : uR"("y":1,)"_s);
			f.adopt(f.pick(u"H"_s), release, 2, hide ? 1 : 0);
			f.saveDraft();
			return;
		}
		f.load(saved, marks);
		f.script.preview = shell.arg(many ? uR"("a":1,"k":1,"k2":1)"_s : uR"("a":1,"k":1)"_s);
		const auto target = f.pick(scenario == "deep"_L1 ? u"A"_s : u"H"_s);
		if(!many && scenario != "one"_L1)
		{
			f.reject(target, release);
			return;
		}
		f.editor.setDraftSelection(2, 4);
		f.adopt(target, release, many ? 3 : 2, many ? 2 : 1);
		QSignalSpy replaced(&f.editor, &workspace::ConfigEditorController::draftReplaced);
		f.editor.undoReset(false);
		QCOMPARE(f.editor.rawText(), saved);
		QVERIFY(f.editor.canRedoReset() && !f.editor.canUndoReset());
		QCOMPARE(replaced.size(), 1);
		QCOMPARE(replaced.first(), (QVariantList{2, 4}));
		f.editor.undoReset(true);
		QCOMPARE(f.editor.rawText(), f.script.preview);
		f.saveDraft();
	}

	void canonicalDraftParentAndBlockers_data()
	{
		QTest::addColumn<QString>("scenario");
		for(const char* name : {"alias", "other", "miss", "full", "empty", "all", "remove"})
		{
			QTest::newRow(name) << QString::fromLatin1(name);
		}
	}

	void canonicalDraftParentAndBlockers()
	{
		QFETCH(QString, scenario);
		ResetFixture f;
		if(scenario == "alias"_L1 || scenario == "other"_L1)
		{
			const auto root = scenario == "alias"_L1 ? u"provider"_s : scenario;
			const QStringList model{root, u"p"_s, u"models"_s, u"m"_s};
			const auto pin = pinAt(model + QStringList{u"reasoning"_s, u"a"_s}, u"A"_s);
			f.load(uR"({"%1":{"p":{"models":{"m":{"reasoning":{"a":2}}}}}})"_s.arg(root), {pin});
			f.editor.setRawText(uR"({"%1":{"p":{"models":{"m":{"thinking":{}}}}}})"_s.arg(root));
			const auto target = f.exact(model + QStringList{u"thinking"_s});
			QVERIFY(target.value(u"available"_s).toBool());
			if(scenario == "alias"_L1)
			{
				const auto count = f.stub.m_requests.size();
				f.editor.resetOverrides(target, false);
				QVERIFY(!f.editor.errorText().isEmpty() && !f.editor.isBusy());
				QCOMPARE(f.stub.m_requests.size(), count);
			}
			else
			{
				f.script.preview = uR"({"other":{"p":{"models":{"m":{}}}}})"_s;
				f.adopt(target, {});
			}
			return;
		}
		if(scenario == "remove"_L1)
		{
			auto removed = change(u"retry"_s, u"U"_s);
			removed.insert(u"kind"_s, u"removed"_s);
			f.load(uR"({"y":2})"_s, {removed, change(u"y"_s, u"Y"_s)});
			f.editor.setRawText(uR"({"y":2,"retry":{"max_delay":1}})"_s);
			f.script.preview = uR"({"y":1,"retry":{"max_delay":1}})"_s;
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
			f.editor.setRawText(uR"({"y":1,"retry":{"max_delay":2}})"_s);
			const QStringList path{u"retry"_s, u"max_delay"_s};
			QCOMPARE(f.exact(path).value(u"draftPaths"_s).toList(), QVariantList{QVariant(path)});
			QVERIFY(f.pick(u"U"_s).isEmpty());
			return;
		}
		f.script.status = u"conflict"_s;
		if(scenario == "empty"_L1 || scenario == "all"_L1)
		{
			f.load(u"{}"_s, {});
			f.editor.setRawText(uR"({"x":1})"_s);
			f.script.preview = u"{}"_s;
			f.reject(f.exact({u"x"_s}), {}, scenario == "all"_L1);
			return;
		}
		auto a = pinAt({u"a"_s, u"n"_s}, u"A"_s);
		auto b = pinAt({u"b"_s, u"n"_s}, u"B"_s);
		a.insert(u"blocked"_s, true);
		b.insert(u"blocked"_s, true);
		const auto mine = change(u"mine"_s, u"M"_s);
		f.load(uR"({"a":{"n":2},"b":{"n":2},"old":1,"mine":2})"_s, {a, b, mine});
		f.script.preview = uR"({"a":null,"b":"b","new":1,"mine":2})"_s;
		if(scenario == "miss"_L1)
		{
			f.reject(f.pick(u"M"_s), {u"M"_s});
			return;
		}
		f.script.previewChanges = {mine};
		const QJsonArray both{u"A"_s, u"B"_s};
		QCOMPARE(f.pick(u"A"_s).value(u"ids"_s).toStringList(), (QStringList{u"A"_s, u"B"_s}));
		f.adopt(f.pick(u"A"_s), both);
		f.editor.setRawText(uR"({"a":null,"b":"b","new":9,"mine":2})"_s);
		f.adopt(f.exact({u"new"_s}), both);
		f.editor.setRawText(uR"({"a":null,"b":"b","new":9,"mine":2})"_s);
		f.script.previewChanges = {};
		f.script.preview = uR"({"a":null,"b":"b","new":1,"mine":1})"_s;
		f.script.status = u"ready"_s;
		f.script.savedChanges = QJsonArray{mine};
		f.reject(f.pick(u"M"_s), {u"A"_s, u"B"_s, u"M"_s});
	}

	void revealedResetPaths_data()
	{
		QTest::addColumn<QString>("scenario");
		for(const char* name : {"forward", "reverse", "visible", "visible-reverse", "only-H", "only-K", "move",
		                        "undo", "redo", "fork", "discard", "trim", "hide", "omit", "reload", "cancel", "late", "reject",
		                        "alias", "miss-alias", "move-alias", "ancestor", "descendant", "present", "scalar", "rules"})
		{
			QTest::newRow(name) << QString::fromLatin1(name);
		}
	}

	void revealedResetPaths()
	{
		QFETCH(QString, scenario);
		ResetFixture f;
		const auto h = hiddenChange(u"H"_s);
		const auto k = hiddenChange(u"K"_s);
		const auto y = change(u"y"_s, u"Y"_s);
		const auto x = change(u"x"_s, u"H"_s);
		const auto a = pinAt({u"agent"_s, u"a"_s, u"can_spawn"_s}, u"A"_s);
		const QJsonArray all{u"Y"_s, u"H"_s, u"K"_s};
		if(scenario.endsWith(u"alias"_s))
		{
			f.load(uR"({"agent":{"a":{"can_spawn":false}},"y":2})"_s, {a, h, y});
			f.editor.setRawText(uR"({"agent":{"a":{"spawn":false}},"y":2})"_s);
			f.script.preview = uR"({"agent":{"a":{"spawn":false}},"y":1})"_s;
			f.script.previewChanges = {pinAt({u"agent"_s, u"a"_s, u"spawn"_s}, u"H"_s)};
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
			if(scenario == "move-alias"_L1)
			{
				f.editor.undoReset(false);
				f.prior = {};
				// Undo keeps the ordinary spawn edit. A is absent, not reintroduced by Save.
				f.script.savedChanges = QJsonArray{pinAt({u"agent"_s, u"a"_s, u"spawn"_s}, u"H"_s), y};
				f.script.previewChanges = {pinAt({u"agent"_s, u"a"_s, u"can_spawn"_s}, u"H"_s)};
				f.reject(f.pick(u"Y"_s), {u"Y"_s});
				return;
			}
			f.script.preview = uR"({"agent":{"a":{"spawn":true}},"y":1})"_s;
			f.script.previewChanges = {};
			if(scenario == "miss-alias"_L1)
			{
				f.script.savedChanges = QJsonArray{pinAt({u"agent"_s, u"a"_s, u"spawn"_s}, u"H"_s)};
				f.reject(f.pick(u"H"_s), {u"Y"_s, u"H"_s});
				return;
			}
			f.adopt(f.pick(u"H"_s), {u"Y"_s, u"H"_s, u"A"_s}, 1, 0);
			f.saveDraft();
			return;
		}
		if(scenario == "cancel"_L1 || scenario == "late"_L1 || scenario == "reject"_L1)
		{
			f.load(uR"({"agent":{"a":{"can_spawn":false}}})"_s, {a, h, k});
			f.editor.setRawText(uR"({"agent":{"a":{"can_spawn":false}},"x":3})"_s);
			f.script.preview = uR"({"agent":{"a":{"spawn":true}},"x":3})"_s;
			f.script.previewChanges = {x};
			if(scenario == "late"_L1)
			{
				f.stub.m_holdPreview = true;
				f.script.previewRelease = QJsonArray{u"A"_s, u"K"_s};
				f.editor.resetOverrides(f.pick(u"A"_s), false);
				QTRY_VERIFY(f.stub.m_heldPreview);
				f.editor.discard();
				f.stub.releasePreview();
				QTRY_VERIFY(!f.editor.isLoading());
				QVERIFY(f.editor.resetReview().isEmpty());
			}
			else if(scenario == "reject"_L1)
			{
				f.script.preview = uR"({"agent":{"a":{"spawn":true}},"x":9})"_s;
				f.reject(f.pick(u"A"_s), {u"A"_s, u"K"_s}, false, false);
				f.editor.discard();
			}
			else
			{
				f.send(f.pick(u"A"_s), {u"A"_s, u"K"_s});
				const auto ticket = f.editor.resetReview().value(u"ticket"_s).toString();
				QVERIFY(!ticket.isEmpty());
				f.editor.resolveResetReview(ticket, false);
				f.editor.discard();
			}
			f.script.preview = uR"({"agent":{"a":{"spawn":true}}})"_s;
			f.script.previewChanges = {k};
			f.adopt(f.pick(u"A"_s), {u"A"_s, u"H"_s}, 1, 1);
			return;
		}
		const bool visible = scenario.startsWith(u"visible"_s);
		const auto agent = visible ? uR"(,"agent":{"a":{"can_spawn":true}})"_s : QString();
		const auto base = uR"({"y":2)"_s + agent + u'}';
		const auto draft = uR"({"x":3,"y":2)"_s + agent + u'}';
		const auto first = uR"({"x":3,"y":1)"_s + agent + u'}';
		f.load(base, {h, visible ? a : k, y});
		f.editor.setRawText(draft);
		f.script.preview = first;
		f.script.previewChanges = {x, visible ? a : k};
		if(scenario == "ancestor"_L1 || scenario == "descendant"_L1 || scenario == "present"_L1
		   || scenario == "scalar"_L1 || scenario == "rules"_L1)
		{
			if(scenario == "ancestor"_L1)
			{
				f.script.previewChanges = {pinAt({u"x"_s, u"c"_s}, u"H"_s), change(u"x"_s, u"K"_s)};
			}
			else if(scenario == "descendant"_L1)
			{
				f.script.previewChanges = {x, pinAt({u"x"_s, u"c"_s}, u"K"_s)};
			}
			else if(scenario == "present"_L1)
			{
				f.script.previewChanges = {change(u"y"_s, u"H"_s)};
			}
			else
			{
				f.script.previewChanges = {pinAt({scenario == "rules"_L1 ? u"tools"_s : u"y"_s, u"c"_s}, u"H"_s)};
			}
			f.reject(f.pick(u"Y"_s), {u"Y"_s});
			return;
		}
		f.adopt(f.pick(u"Y"_s), {u"Y"_s});
		f.script.previewChanges = {};
		if(scenario == "reload"_L1 || scenario == "discard"_L1)
		{
			f.editor.discard();
			f.prior = {};
			if(scenario == "reload"_L1)
			{
				f.editor.open();
				QTRY_VERIFY(f.editor.canEdit() && !f.editor.isLoading());
				f.script.preview = uR"({"y":2,"agent":{"a":{"spawn":true}}})"_s;
				f.adopt(f.pick(u"H"_s), {u"H"_s, u"K"_s}, 1, 1);
				return;
			}
			f.script.preview = uR"({"x":1,"y":2})"_s;
			f.reject(f.pick(u"H"_s), {u"H"_s, u"K"_s});
			return;
		}
		if(scenario == "undo"_L1 || scenario == "redo"_L1 || scenario == "fork"_L1)
		{
			f.editor.undoReset(false);
			if(scenario != "redo"_L1)
			{
				f.prior = {};
				if(scenario == "fork"_L1)
				{
					f.editor.setRawText(draft + u'\n');
				}
				f.script.preview = uR"({"x":1,"y":2})"_s;
				f.script.savedChanges = QJsonArray{x, k, y};
				f.reject(f.pick(u"H"_s), {u"H"_s, u"K"_s});
				return;
			}
			f.editor.undoReset(true);
		}
		if(scenario == "hide"_L1 || scenario == "omit"_L1 || scenario == "trim"_L1)
		{
			for(int i = 0; i < (scenario == "trim"_L1 ? 13 : 1); ++i)
			{
				f.editor.setRawText(uR"({"t":1,"y":1})"_s);
				f.script.preview = uR"({"y":1})"_s;
				f.script.previewChanges = scenario == "omit"_L1 ? QJsonArray{k} : QJsonArray{h, k};
				f.adopt(f.exact({u"t"_s}), {u"Y"_s});
			}
			f.script.previewChanges = {change(u"other"_s, u"H"_s)};
			f.reject(f.pick(u"K"_s), {u"Y"_s, u"K"_s});
			return;
		}
		f.script.preview = uR"({"x":1,"y":1})"_s;
		if(visible)
		{
			f.script.preview = first;
			f.script.savedChanges = QJsonArray{x, a};
			f.reject(f.pick(scenario == "visible"_L1 ? u"H"_s : u"A"_s), {u"Y"_s, u"A"_s, u"H"_s});
		}
		else if(scenario == "only-H"_L1)
		{
			f.script.previewChanges = {k};
			f.adopt(f.pick(u"H"_s), {u"Y"_s, u"H"_s});
			f.saveDraft();
		}
		else if(scenario == "only-K"_L1 || scenario == "move"_L1)
		{
			f.script.preview = uR"({"x":3,"y":1,"z":1})"_s;
			if(scenario == "move"_L1)
			{
				f.script.previewChanges = {change(u"y"_s, u"H"_s)};
				f.script.savedChanges = QJsonArray{x, k};
				f.reject(f.pick(u"K"_s), {u"Y"_s, u"K"_s});
				return;
			}
			f.script.previewChanges = {x};
			f.adopt(f.pick(u"K"_s), {u"Y"_s, u"K"_s});
			f.script.savedChanges = QJsonArray{x};
			f.saveDraft();
		}
		else
		{
			// Only Y was released. H still writes x:3, so its row cannot be redacted.
			f.script.savedChanges = QJsonArray{x, k};
			f.reject(f.pick(scenario == "reverse"_L1 ? u"K"_s : u"H"_s), all);
		}
	}

	void resetPreservesOtherRoots_data()
	{
		QTest::addColumn<QString>("sent");
		QTest::addColumn<QString>("back");
		QTest::addColumn<bool>("accept");
		QTest::newRow("old") << uR"("x":9)"_s << uR"("x":1)"_s << false;
		QTest::newRow("current") << uR"("x":9)"_s << uR"("x":9)"_s << true;
		QTest::newRow("added") << uR"("x":9)"_s << uR"("x":9,"z":null)"_s << false;
		QTest::newRow("dropped") << uR"("x":9,"z":null)"_s << uR"("x":9)"_s << false;
		QTest::newRow("array") << uR"("x":[1,2])"_s << uR"("x":[2,1])"_s << false;
		QTest::newRow("rules") << uR"("delay":{"a":1,"b":2})"_s << uR"("delay":{"b":2,"a":1})"_s << false;
		QTest::newRow("exact") << uR"("x":0.10000000000000001)"_s << uR"("x":0.1)"_s << false;
		QTest::newRow("integer") << uR"("mcp":{"m":{"timeout":1000.0}})"_s << uR"("mcp":{"m":{"timeout":1000}})"_s << false;
		QTest::newRow("payload") << uR"("agent":{"a":{"custom":1e0}})"_s << uR"("agent":{"a":{"custom":1}})"_s << false;
		QTest::newRow("ordinary") << uR"("x":{"a":1.00e3,"b":2})"_s << uR"("x": {"b":2,"a":1000})"_s << true;
		QTest::newRow("extra-before-prompt") << QString() << QString() << false;
	}

	void resetPreservesOtherRoots()
	{
		QFETCH(QString, sent);
		QFETCH(QString, back);
		QFETCH(bool, accept);
		ResetFixture f;
		if(sent.isEmpty())
		{
			const auto a = pinAt({u"agent"_s, u"a"_s, u"can_spawn"_s}, u"A"_s);
			f.load(uR"({"agent":{"a":{"can_spawn":true}},"x":1})"_s, {a, hiddenChange(u"H"_s)});
			f.editor.setRawText(uR"({"agent":{"a":{"can_spawn":true}},"x":9})"_s);
			f.script.preview = uR"({"agent":{"a":{"spawn":false}},"x":1})"_s;
			f.reject(f.pick(u"A"_s), {u"A"_s, u"H"_s});
			return;
		}
		f.load(uR"({"n":2,"x":1})"_s, {change(u"n"_s, u"N"_s)});
		f.editor.setRawText(uR"({"n":2,)"_s + sent + u'}');
		f.script.preview = uR"({"n":1,)"_s + back + u'}';
		if(!accept)
		{
			f.reject(f.pick(u"N"_s), {u"N"_s});
			return;
		}
		f.script.previewChanges = {change(u"x"_s)};
		f.adopt(f.pick(u"N"_s), {u"N"_s});
		f.saveDraft();
	}

	void saveKeepsBindingAndKnownPaths_data()
	{
		QTest::addColumn<QString>("scenario");
		QTest::addColumn<bool>("accept");
		for(const char* name : {"url", "name", "auto_update", "interval_minutes", "update_on_startup", "local", "unlink",
		                        "known-move", "visible-move", "same-move"})
		{
			QTest::newRow(name) << QString::fromLatin1(name) << false;
		}
		for(const char* name : {"state", "known-stays", "known-hidden", "known-omit", "known-new"})
		{
			QTest::newRow(name) << QString::fromLatin1(name) << true;
		}
	}

	void saveKeepsBindingAndKnownPaths()
	{
		QFETCH(QString, scenario);
		QFETCH(bool, accept);
		ResetFixture f;
		const bool known = scenario.startsWith(u"known-"_s);
		const bool local = scenario == "local"_L1;
		const bool same = scenario == "same-move"_L1;
		const auto x = change(u"x"_s, u"H"_s);
		if(known)
		{
			f.load(uR"({"y":2})"_s, {hiddenChange(u"H"_s), change(u"y"_s, u"Y"_s)});
			f.editor.setRawText(uR"({"x":3,"y":2})"_s);
			f.script.preview = uR"({"x":3,"y":1})"_s;
			f.script.previewChanges = {x};
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
			f.script.changes = {x};
			if(scenario == "known-hidden"_L1)
			{
				f.editor.setRawText(uR"({"y":1})"_s);
				f.script.changes = {hiddenChange(u"H"_s)};
			}
			if(scenario == "known-omit"_L1)
			{
				f.editor.setRawText(uR"({"x":1,"y":1})"_s);
				f.script.changes = {};
			}
			if(scenario == "known-new"_L1)
			{
				f.editor.setRawText(uR"({"x":3,"y":9})"_s);
				f.script.changes.append(change(u"y"_s, u"new"_s));
			}
		}
		else
		{
			f.load(uR"({"x":2,"y":1,"k":1})"_s, {x}, local);
			f.editor.setRawText(same ? f.stub.m_activeRaw + u'\n' : u"{\"x\":2,\"y\":1,\"k\":2}\n"_s);
		}
		const auto draft = f.editor.rawText();
		const auto original = f.stub.m_activeSubscription;
		if(!same)
		{
			f.stub.m_activeRaw = draft;
			++f.script.generation;
		}
		if(scenario.endsWith(u"-move"_s))
		{
			f.script.changes = {change(u"y"_s, u"H"_s)};
		}
		else if(local)
		{
			f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		}
		else if(scenario == "unlink"_L1)
		{
			f.stub.m_activeSubscription.reset();
		}
		else if(scenario == "state"_L1)
		{
			f.stub.m_activeSubscription->insert(u"last_checked_at"_s, 123);
			f.stub.m_activeSubscription->insert(u"last_updated_at"_s, 120);
			f.stub.m_activeSubscription->insert(u"last_error"_s, u"older"_s);
		}
		else if(!known)
		{
			QJsonValue value = true;
			if(scenario == "name"_L1)
			{
				value = u""_s;
			}
			if(scenario == "url"_L1)
			{
				value = u"https://example.org"_s;
			}
			if(scenario == "interval_minutes"_L1)
			{
				value = 180;
			}
			f.stub.m_activeSubscription->insert(scenario, value);
		}
		f.script.saveReply = f.stub.snapshot(f.file);
		f.stub.m_activeSubscription = original;
		f.script.generation = 1;
		QSignalSpy saved(&f.editor, &workspace::ConfigEditorController::saved);
		QSignalSpy failed(&f.editor, &workspace::ConfigEditorController::saveFailed);
		QSignalSpy toast(&f.editor, &workspace::ConfigEditorController::toastRequested);
		const auto count = f.stub.m_requests.size();
		f.editor.save();
		QTRY_COMPARE(f.stub.m_requests.size(), count + 1);
		QTRY_COMPARE(saved.size() + failed.size(), 1);
		const auto request = f.stub.m_requests.last();
		QCOMPARE(request.value(u"op"_s).toString(), u"save_config_file"_s);
		QCOMPARE(request.value(u"content"_s).toString(), draft);
		QCOMPARE(request.value(u"release_ids"_s).toArray(), f.prior);
		QCOMPARE(saved.size(), accept ? 1 : 0);
		QCOMPARE(f.editor.canEdit(), accept);
		QCOMPARE(f.editor.isDirty(), !accept);
		if(!accept)
		{
			QVERIFY(toast.isEmpty() && !f.editor.errorText().isEmpty());
			QCOMPARE(f.editor.rawText(), draft);
			QCOMPARE(f.editor.canUndoReset(), known);
			f.editor.discard();
			QVERIFY(!f.editor.canEdit());
			f.editor.reloadFromDisk();
			QTRY_VERIFY(f.editor.canEdit() && !f.editor.isBusy());
			QCOMPARE(f.stub.m_requests.size(), count + 2);
			QCOMPARE(failed.size(), 1);
			QVERIFY(saved.isEmpty());
		}
	}

	void revokingReviewCannotReviveHistory_data()
	{
		scenarios({"discard-undo", "discard-redo", "clear-undo", "clear-redo", "reset-undo", "reset-redo", "cancel"});
	}

	void revokingReviewCannotReviveHistory()
	{
		QFETCH(QString, scenario);
		ResetFixture f;
		auto& e = f.editor;
		const auto base = uR"({"n":2,"agent":{"a":{"can_spawn":true}},"x":1})"_s;
		const auto a = withKind(pinAt({u"agent"_s, u"a"_s, u"can_spawn"_s}, u"A"_s), u"added"_s);
		const auto h = hiddenChange(u"H"_s);
		const auto n = change(u"n"_s, u"N"_s);
		f.load(base, {n, a, h});
		const auto initial = e.subscriptionChanges();
		e.setRawText(uR"({"n":2,"agent":{"a":{"can_spawn":true}},"x":9})"_s);
		f.script.preview = uR"({"n":1,"agent":{"a":{"can_spawn":true}},"x":9})"_s;
		f.script.previewChanges = {a, h, change(u"x"_s)};
		f.adopt(f.pick(u"N"_s), {u"N"_s});
		const bool redo = scenario.endsWith(u"redo"_s);
		f.script.previewChanges = {change(u"x"_s)};
		if(redo)
		{
			e.undoReset(false);
			f.prior = {};
			f.script.previewChanges.prepend(n);
		}
		QCOMPARE(e.canUndoReset(), !redo);
		QCOMPARE(e.canRedoReset(), redo);
		const auto before = e.rawText();
		const auto marks = e.subscriptionChanges();
		f.script.preview = uR"({"n":%1,"agent":{"a":{"spawn":true}},"x":9})"_s.arg(redo ? 2 : 1);
		f.checkTarget(f.pick(u"A"_s), {u"A"_s});
		auto release = f.prior;
		release.append(u"A"_s);
		release.append(u"H"_s);
		e.setDraftSelection(1, 2);
		f.send(f.pick(u"A"_s), release);
		const auto review = e.resetReview();
		const auto ticket = review.value(u"ticket"_s).toString();
		QVERIFY(!ticket.isEmpty() && e.isBusy() && !e.isLoading());
		QCOMPARE(review.size(), 3);
		QCOMPARE(review.value(u"count"_s).toInt(), 1);
		QCOMPARE(review.value(u"hiddenCount"_s).toInt(), 1);
		if(scenario == "cancel"_L1)
		{
			e.resolveResetReview(ticket, false);
			QVERIFY(e.canUndoReset() && !e.isBusy());
			e.undoReset(false);
			QVERIFY(e.canRedoReset() && e.rawText() != before);
			e.undoReset(true);
			QCOMPARE(e.rawText(), before);
			f.saveDraft();
			return;
		}
		const bool discard = scenario.startsWith(u"discard"_s);
		const bool reset = scenario.startsWith(u"reset"_s);
		const auto expected = discard ? base : reset ? u"{}\n"_s : before;
		QSignalSpy replaced(&e, &Editor::draftReplaced);
		int calls = 0;
		const auto check = [&] {
			QVERIFY(e.resetReview().isEmpty() && !e.isBusy() && !e.canUndoReset() && !e.canRedoReset());
			QCOMPARE(e.rawText(), expected);
			QCOMPARE(e.isDirty(), !discard && !reset);
			QCOMPARE(e.subscriptionChanges(), discard ? initial : reset ? QVariantList{} : marks);
		};
		connect(&e, &Editor::busyStateChanged, &e, [&] {
			++calls;
			check();
			e.undoReset(redo);
			check();
		}, Qt::SingleShotConnection);
		if(discard)
		{
			e.discard();
			f.prior = {};
		}
		else if(reset)
		{
			e.reset();
		}
		else
		{
			e.clearResetHistory();
		}
		QCOMPARE(calls, 1);
		check();
		e.resolveResetReview(ticket, true);
		e.undoReset(false);
		e.undoReset(true);
		check();
		QCOMPARE(replaced.size(), discard ? 1 : 0);
		if(discard)
		{
			QCOMPARE(replaced.first(), (QVariantList{0, 0}));
			e.setRawText(uR"({"n":2,"agent":{"a":{"can_spawn":true}},"x":7})"_s);
		}
		if(!reset)
		{
			f.saveDraft();
		}
	}

	void saveOwnsFirstNotification_data()
	{
		scenarios({"preview", "preview-reverse", "save", "save-reverse", "correctable", "unknown"});
	}

	void saveOwnsFirstNotification()
	{
		QFETCH(QString, scenario);
		DispatchFixture f;
		f.prepare(true);
		auto& e = f.editor;
		const auto previews = f.calls(f.preview);
		const auto writes = f.calls(f.write);
		const auto original = f.fake.onRequest;
		QList<QJsonObject> held;
		f.fake.onRequest = [&](const QJsonObject& request) {
			const auto op = request.value(u"op"_s).toString();
			if(op == f.write || op == f.preview)
				held.append(request);
			else
				original(request);
		};
		int calls = 0;
		bool owned = false;
		connect(&e, &Editor::errorTextChanged, &e, [&] {
			++calls;
			owned = e.isSaving() && e.errorText().isEmpty();
			if(scenario.startsWith(u"save"_s))
				e.save();
			else
				e.resetOverrides(f.pick(u"Y"_s), false);
		}, Qt::SingleShotConnection);
		e.save();
		f.barrier();
		f.fake.onRequest = original;
		if(scenario.endsWith(u"reverse"_s))
		{
			std::reverse(held.begin(), held.end());
		}
		const bool unknown = scenario == "unknown"_L1;
		const bool refused = unknown || scenario == "correctable"_L1;
		for(const auto& r : std::as_const(held))
		{
			if(refused && r.value(u"op"_s).toString() == f.write)
				f.fake.fail(r, u"refused"_s, unknown ? u"future_code"_s : u"invalid_reset"_s);
			else
				original(r);
		}
		f.barrier();
		QCOMPARE(calls, 1);
		QCOMPARE(f.calls(f.preview), previews);
		QCOMPARE(f.calls(f.write), writes + 1);
		QVERIFY(owned && !e.isBusy());
		QCOMPARE(held.size(), 1);
		QCOMPARE(held.first().value(u"content"_s).toString(), f.edited);
		QCOMPARE(held.first().value(u"release_ids"_s).toArray(), f.prior);
		QCOMPARE(f.saved.size(), refused ? 0 : 1);
		QCOMPARE(f.failed.size(), refused ? 1 : 0);
		QCOMPARE(e.canEdit(), !unknown);
		if(unknown)
		{
			e.discard();
			QVERIFY(!e.canEdit());
			return;
		}
		if(!refused)
			f.prior = {};
		f.script.preview = uR"({"n":1,"y":1,"x":9})"_s;
		auto ids = f.prior;
		ids.append(u"Y"_s);
		f.adopt(f.pick(u"Y"_s), ids);
		f.saveDraft();
	}

	void saveExitOwnership_data()
	{
		scenarios({"backup", "reset-open", "new-save", "state", "edit", "normal", "saved-load", "info-reset", "destroy"});
	}

	void saveExitOwnership()
	{
		QFETCH(QString, scenario);
		DispatchFixture f;
		const bool destroy = scenario == "destroy"_L1;
		std::unique_ptr<Editor> temporary;
		if(destroy)
		{
			QTRY_VERIFY(f.connection.isConnected());
			f.stub.m_activeRaw = f.base;
			temporary = std::make_unique<Editor>(f.connection, f.backendConfig);
			temporary->open();
			QTRY_VERIFY(temporary->canEdit() && !temporary->isBusy());
			temporary->setValueAt({u"y"_s}, 3);
			QVERIFY(temporary->isDirty());
		}
		else
		{
			f.prepare(false, true);
			QVERIFY(!QTest::currentTestFailed());
			QVERIFY(f.editor.canUndoReset() && f.editor.rawText() == f.base);
		}
		QPointer<Editor> e = destroy ? temporary.get() : &f.editor;
		const auto sent = destroy ? e->patcher().toJson() : f.base;
		const auto binding = e->selectedSubscription();
		const auto revision = f.stub.revision(f.file);
		const auto version = e->draftSerial();
		const auto read = u"get_config_files"_s;
		const auto reads = f.calls(read), previews = f.calls(f.preview);
		const auto start = f.fake.requests().size();
		const auto changed = uR"({"n":2,"y":3,"x":1})"_s;
		const bool backup = scenario == "backup"_L1 || scenario == "saved-load"_L1;
		const bool reset = scenario == "reset-open"_L1;
		const bool state = scenario == "state"_L1;
		const bool nested = scenario == "new-save"_L1;
		const bool edit = scenario == "edit"_L1;
		const bool normal = scenario == "normal"_L1;
		const bool info = scenario == "info-reset"_L1;
		f.stub.m_warnings = {u"warning"_s};
		QList<QJsonObject> held;
		const auto answer = f.fake.onRequest;
		f.fake.onRequest = [&](const QJsonObject& request) {
			const auto op = request.value(u"op"_s).toString();
			if(op == f.write || (op == read && request.contains(u"cwd"_s)))
				held.append(request);
			else
				answer(request);
		};

		// S/L = saving/loading, - = idle, +/! = saved/failed, i/w = Info/Warn.
		QString trace;
		bool started = false, installed = false, validSuccess = true;
		int exits = 0;
		QObject observer;
		connect(e.data(), &Editor::busyStateChanged, &observer, [&] {
			trace += e->isSaving() ? u'S' : e->isLoading() ? u'L' : u'-';
		});
		connect(e.data(), &Editor::saved, &observer, [&] {
			trace += u'+';
			validSuccess &= !e->isBusy() && e->canEdit() && !e->isDirty();
			if(scenario == "saved-load"_L1 && trace.count(u'+') == 1)
				e->loadFile(f.stub.m_backupFile);
		});
		connect(e.data(), &Editor::saveFailed, &observer, [&] { trace += u'!'; });
		connect(e.data(), &Editor::toastRequested, &observer, [&](const QString& level) {
			trace += level == "info"_L1 ? u'i' : level == "warn"_L1 ? u'w' : u'?';
			if(info && level == "info"_L1)
				e->reset();
		});
		QMetaObject::Connection exit;
		exit = connect(e.data(), &Editor::busyStateChanged, &observer, [&] {
			if(e->isSaving())
			{
				started = true;
				return;
			}
			if(!started)
				return;
			disconnect(exit);
			++exits;
			installed = trace == "S-"_L1 && !e->isLoading() && !e->isBusy() && e->canEdit() && !e->isDirty()
				&& e->draftSerial() == version + 1 && e->errorText().isEmpty() && e->rawText() == sent
				&& !e->canUndoReset() && !e->canRedoReset() && e->resetReview().isEmpty()
				&& e->selectedSubscription() == binding && (destroy || (e->editStatus() == "ready"_L1
				    && e->subscriptionChanges().size() == 1 && f.pick(u"N"_s).isEmpty() && !f.pick(u"Y"_s).isEmpty()));
			if(destroy)
				temporary.reset();
			else if(scenario == "backup"_L1)
				e->loadFile(f.stub.m_backupFile);
			else if(reset)
			{
				e->reset();
				e->open();
			}
			else if(state)
				f.connection.stateChanged();
			else if(edit || nested)
			{
				e->setRawText(changed);
				if(nested)
					e->save();
			}
		});
		const auto cleanup = qScopeGuard([&] {
			disconnect(exit);
			if(e)
				disconnect(e.data(), nullptr, &observer, nullptr);
			f.fake.onRequest = answer;
		});

		e->save();
		QTRY_COMPARE(held.size(), 1);
		QVERIFY(e->isSaving() && !e->isLoading());
		const auto first = held.takeFirst();
		QCOMPARE(f.calls(f.write), 1);
		QVERIFY(f.fake.requests().at(start) == first && first.contains(u"id"_s));
		QVERIFY(first.value(u"file"_s) == f.file && first.value(u"content"_s) == sent);
		QCOMPARE(first.contains(u"expected_revision"_s), !destroy);
		QCOMPARE(first.contains(u"release_ids"_s), !destroy);
		if(!destroy)
		{
			QVERIFY(first.value(u"expected_revision"_s) == revision);
			QVERIFY(first.value(u"release_ids"_s).toArray() == QJsonArray{u"N"_s});
		}
		answer(first);
		QTRY_COMPARE(exits, 1);
		QVERIFY(installed);
		if(destroy)
		{
			QVERIFY(!e && !temporary);
			f.fake.onRequest = answer;
			f.load(sent, {}, true);
			QVERIFY(!QTest::currentTestFailed());
			QVERIFY(f.editor.rawText() == sent && f.editor.canEdit() && !f.editor.isBusy());
			QCOMPARE(trace, u"S-"_s);
			QCOMPARE(f.calls(f.write), 1);
			return;
		}
		const auto next = f.stub.revision(f.file);
		QVERIFY(next != revision && f.stub.m_activeRaw == f.base);
		QCOMPARE(f.calls(f.preview), previews);
		QVERIFY(validSuccess);
		if(normal || info)
		{
			QCOMPARE(trace, normal ? u"S-+iw"_s : u"S-+i"_s);
			QCOMPARE(e->canEdit(), normal);
			QVERIFY(!e->isBusy());
			QCOMPARE(f.calls(read), reads);
			QCOMPARE(f.calls(f.write), 1);
			return;
		}
		if(state)
		{
			QCOMPARE(trace, u"S-"_s);
			QVERIFY(!e->canEdit() && !e->isBusy() && e->rawText() == f.base);
			e->loadFile(f.file);
		}
		const auto file = backup ? f.stub.m_backupFile : f.file;
		const bool loads = backup || reset || state;
		QString expected = scenario == "saved-load"_L1 ? u"S-+"_s : u"S-"_s;
		QJsonValue lastId = first.value(u"id"_s);
		if(loads)
		{
			QVERIFY(e->isLoading() && !e->isSaving());
			QTRY_COMPARE(held.size(), 1);
			const auto get = held.takeFirst();
			QVERIFY(get.value(u"op"_s) == read && get.contains(u"file"_s) == !reset);
			QVERIFY(reset || get.value(u"file"_s) == file);
			QVERIFY(get.contains(u"id"_s) && get.value(u"id"_s) != lastId);
			lastId = get.value(u"id"_s);
			QCOMPARE(trace, expected + u'L');
			answer(get);
			QTRY_VERIFY(!e->isBusy() && e->canEdit() && !e->isDirty());
			QVERIFY(e->selectedFile() == file && e->rawText() == (backup ? f.stub.m_backupRaw : f.base));
			expected += u"L-"_s;
		}
		if(edit)
		{
			expected += u'!';
			QVERIFY(e->canEdit() && !e->isBusy() && e->isDirty() && e->rawText() == changed);
			e->discard();
			QVERIFY(!e->isDirty() && e->rawText() == f.base && f.pick(u"N"_s).isEmpty() && !f.pick(u"Y"_s).isEmpty());
		}
		const auto content = backup ? uR"({"model":"p/b"})"_s + u'\n' : changed;
		if(!nested)
		{
			QCOMPARE(trace, expected);
			QVERIFY(e->setMode(u"json"_s));
			e->setRawText(content);
			e->save();
		}
		QVERIFY(e->isSaving() && !e->isLoading() && e->isDirty());
		QTRY_COMPARE(held.size(), 1);
		QCOMPARE(trace, expected + u'S');
		const auto second = held.takeFirst();
		QVERIFY(second.contains(u"id"_s) && second.value(u"id"_s) != first.value(u"id"_s) && second.value(u"id"_s) != lastId);
		QVERIFY(second.value(u"op"_s) == f.write && second.value(u"file"_s) == file && second.value(u"content"_s) == content);
		QVERIFY(!second.contains(u"release_ids"_s) && second.contains(u"expected_revision"_s) == !backup);
		QVERIFY(backup || second.value(u"expected_revision"_s) == next);
		answer(second);
		QTRY_VERIFY(!e->isBusy());
		QCOMPARE(trace, expected + u"S-+iw"_s);
		QVERIFY(validSuccess && e->canEdit() && !e->isDirty() && e->rawText() == content);
		QCOMPARE(f.calls(read), reads + int(loads));
		QCOMPARE(f.calls(f.write), 2);
		QCOMPARE(f.calls(f.preview), previews);
	}

	void loadFileRechecksAfterClear_data()
	{
		scenarios({"write-first", "read-first", "correctable", "locked", "roundtrip", "ordinary"});
	}

	void loadFileRechecksAfterClear()
	{
		QFETCH(QString, scenario);
		DispatchFixture f;
		f.load(f.base, {change(u"n"_s, u"N"_s), change(u"y"_s, u"Y"_s)});
		QVERIFY(!QTest::currentTestFailed());
		auto& e = f.editor;
		const auto read = u"get_config_files"_s;
		QCOMPARE(f.calls(read), 1);
		QJsonObject initial;
		for(const auto& request : f.fake.requests())
		{
			if(request.value(u"op"_s) == read)
				initial = request;
		}
		QVERIFY(!initial.value(u"cwd"_s).toString().isEmpty());
		e.resetOverrides({}, false);
		QVERIFY(!e.errorText().isEmpty() && !e.isDirty() && e.canEdit() && !e.isBusy());
		QCOMPARE(f.calls(f.preview), 0);
		const bool ordinary = scenario == "ordinary"_L1;
		const bool roundtrip = scenario == "roundtrip"_L1;
		const bool write = !ordinary && !roundtrip;
		const bool locked = scenario == "locked"_L1;
		const bool refused = locked || scenario == "correctable"_L1;
		const auto revision = f.stub.revision(f.file);
		const auto version = e.draftSerial();
		const auto draft = uR"({"n":2,"y":3,"x":1})"_s;
		const auto later = uR"({"n":2,"y":4,"x":1})"_s;
		const auto base = f.fake.requests().size();
		const auto answer = f.fake.onRequest;
		QList<QJsonObject> held;
		int barriers = 0, clears = 0;
		bool idle = false, edited = false, claimed = false;
		QVariantList marks;
		QSignalSpy files(&e, &Editor::filesChanged);
		QString trace;
		QObject observer;
		connect(&e, &Editor::busyStateChanged, &observer, [&] {
			trace += e.isSaving() && e.isLoading() ? u'B' : e.isSaving() ? u'S' : e.isLoading() ? u'L' : u'-';
		});
		connect(&e, &Editor::saved, &observer, [&] { trace += u'+'; });
		connect(&e, &Editor::saveFailed, &observer, [&] { trace += u'!'; });
		connect(&e, &Editor::toastRequested, &observer, [&](const QString& level) { trace += level == "info"_L1 ? u'i' : u'?'; });
		QMetaObject::Connection clear;
		const auto cleanup = qScopeGuard([&] {
			disconnect(clear);
			disconnect(&e, nullptr, &observer, nullptr);
			f.fake.onRequest = answer;
		});
		f.fake.onRequest = [&](const QJsonObject& request) {
			const auto op = request.value(u"op"_s).toString();
			if(op == f.write || (op == read && request.contains(u"cwd"_s)))
				held.append(request);
			else
				answer(request);
		};
		clear = connect(&e, &Editor::errorTextChanged, &e, [&] {
			if(!e.errorText().isEmpty())
				return;
			disconnect(clear);
			++clears;
			idle = !e.isBusy() && !e.isLoading() && !e.isSaving() && !e.isDirty() && e.canEdit();
			if(ordinary)
				return;
			e.setRawText(draft);
			edited = e.canEdit() && e.isDirty() && e.parseError().isEmpty() && e.draftSerial() > version;
			marks = e.subscriptionChanges();
			if(roundtrip)
			{
				e.setRawText(f.base);
				return;
			}
			e.save();
			claimed = e.isSaving() && e.isBusy() && !e.isLoading();
		});

		// A barrier is a named Get without cwd on the same connection. It is
		// never owned by the editor and must not be counted as a business read.
		const auto sync = [&] {
			++barriers;
			f.barrier();
			return !QTest::currentTestFailed();
		};
		const auto traffic = [&] {
			QList<QJsonObject> business;
			QList<QJsonValue> ids;
			int observed = 0;
			for(const auto& r : f.fake.requests().mid(base))
			{
				const auto op = r.value(u"op"_s).toString();
				if(op != read && op != f.write)
					continue;
				const auto id = r.value(u"id"_s);
				if(id.isUndefined() || ids.contains(id) || r.value(u"file"_s) != f.file)
					return std::optional<QList<QJsonObject>>{};
				ids.append(id);
				if(op == read && !r.contains(u"cwd"_s))
					++observed;
				else if(r.value(u"cwd"_s) == initial.value(u"cwd"_s))
					business.append(r);
				else
					return std::optional<QList<QJsonObject>>{};
			}
			return observed == barriers ? std::optional{business} : std::nullopt;
		};

		e.loadFile(e.selectedFile());
		const bool saving = e.isSaving(), loading = e.isLoading();
		if(!sync())
			return;
		f.fake.onRequest = answer;
		const auto before = f.stub.snapshot(f.file);
		auto replies = held;
		if(scenario == "read-first"_L1)
			std::reverse(replies.begin(), replies.end());
		// Answer exactly the packets received, including the old tree's stray
		// Get. Its contents must not depend on whether Save was answered first.
		for(const auto& r : std::as_const(replies))
		{
			if(r.value(u"op"_s) == read)
				f.fake.respond(r, before);
			else if(refused)
				f.fake.fail(r, u"refused"_s, locked ? u"config_unavailable"_s : u"invalid_reset"_s);
			else
				answer(r);
			if(!sync())
				return;
		}
		QCOMPARE(clears, 1);
		QVERIFY(idle && (ordinary || edited) && claimed == write);
		const auto received = traffic();
		QVERIFY(received && *received == held);
		if(write)
			QVERIFY(!held.isEmpty() && held.first().value(u"op"_s) == f.write);
		QCOMPARE(saving, write);
		QCOMPARE(loading, ordinary);
		const auto expected = ordinary ? u"L-"_s : roundtrip ? QString() : refused ? u"S!-"_s : u"S-+i"_s;
		QCOMPARE(trace, expected);
		QCOMPARE(held.size(), int(write || ordinary));
		QCOMPARE(f.calls(f.preview), 0);
		QCOMPARE(f.calls(f.write), int(write));
		QCOMPARE(f.calls(read), 1 + barriers + int(ordinary));
		QVERIFY(!e.isBusy() && !e.isLoading() && !e.isSaving());
		QCOMPARE(files.size(), int(ordinary || (write && !refused)));
		QCOMPARE(f.saved.size(), int(write && !refused));
		QCOMPARE(f.failed.size(), int(refused));
		QCOMPARE(f.toast.size(), int(write && !refused));
		QCOMPARE(e.canEdit(), !locked);
		QCOMPARE(e.isDirty(), refused);
		QCOMPARE(e.errorText().isEmpty(), !refused);
		QVERIFY(e.selectedFile() == f.file && e.rawText() == (write ? draft : f.base));
		if(!write)
		{
			QVERIFY(e.draftSerial() > version);
			QVERIFY(!ordinary || held.first().value(u"op"_s) == read);
			return;
		}
		const auto first = held.first();
		QVERIFY(first.value(u"content"_s) == draft && first.value(u"expected_revision"_s) == revision);
		QVERIFY(!first.contains(u"release_ids"_s) && e.subscriptionChanges() == marks);
		const auto next = f.stub.revision(f.file);
		QCOMPARE(next == revision, refused);
		if(locked)
		{
			e.save();
			if(!sync())
				return;
			QCOMPARE(f.calls(f.write), 1);
			QCOMPARE(f.failed.size(), 2);
			QVERIFY(!e.canEdit() && e.isDirty() && !e.isBusy() && e.rawText() == draft);
			e.discard();
			QVERIFY(!e.canEdit() && !e.isDirty() && e.rawText() == f.base);
			e.loadFile(e.selectedFile());
			if(!sync())
				return;
			QCOMPARE(files.size(), 1);
			QVERIFY(e.canEdit() && !e.isBusy() && !e.isDirty() && e.rawText() == f.base);
		}
		e.setRawText(later);
		QVERIFY(e.isDirty() && e.canEdit() && e.parseError().isEmpty());
		e.save();
		if(!sync())
			return;
		const auto all = traffic();
		QVERIFY(all && all->size() == 2 + int(locked));
		QVERIFY(all->first() == first && (!locked || all->at(1).value(u"op"_s) == read));
		const auto second = all->last();
		QVERIFY(second.value(u"op"_s) == f.write && second.value(u"expected_revision"_s) == next);
		QVERIFY(second.value(u"content"_s) == later && !second.contains(u"release_ids"_s));
		QCOMPARE(f.calls(read), 1 + barriers + int(locked));
		QCOMPARE(f.calls(f.write), 2);
		QCOMPARE(f.calls(f.preview), 0);
		QCOMPARE(f.saved.size(), refused ? 1 : 2);
		QCOMPARE(f.failed.size(), int(refused) + int(locked));
		QCOMPARE(trace, expected + (locked ? u"!L-"_s : QString()) + u"S-+i"_s);
		QVERIFY(e.canEdit() && !e.isDirty() && !e.isBusy() && e.rawText() == later && e.errorText().isEmpty());
	}

	void saveRechecksBeforeDispatch_data()
	{
		scenarios({"discard", "equal", "local", "error-discard", "roundtrip", "mode", "history", "reset", "state",
		           "destroy", "sent-discard", "sent-reset", "sent-state", "missing", "lf", "visual", "invalid", "clean"});
	}

	void saveRechecksBeforeDispatch()
	{
		QFETCH(QString, scenario);
		DispatchFixture f;
		auto& e = f.editor;
		const bool local = scenario == "local"_L1;
		if(scenario == "destroy"_L1)
		{
			QTRY_VERIFY(f.connection.isConnected());
			auto temporary = std::make_unique<Editor>(f.connection, f.backendConfig);
			temporary->open();
			QTRY_VERIFY(temporary->canEdit());
			temporary->setValueAt({u"delay"_s}, 2);
			connect(temporary.get(), &Editor::busyStateChanged, this, [&] { temporary.reset(); }, Qt::SingleShotConnection);
			temporary->save();
			QVERIFY(!temporary);
			f.load(f.base, {}, true);
			QCOMPARE(f.calls(f.write), 0);
			return;
		}
		if(scenario == "missing"_L1 || scenario == "lf"_L1 || scenario == "visual"_L1 || scenario == "invalid"_L1 || scenario == "clean"_L1)
		{
			f.stub.m_activeExists = scenario != "missing"_L1;
			f.load(u"{}"_s, {}, true);
			if(scenario == "visual"_L1)
			{
				QVERIFY(e.setMode(u"visual"_s));
				e.setValueAt({u"delay"_s}, 2);
			}
			else if(scenario == "invalid"_L1 || scenario == "lf"_L1)
				e.setRawText(scenario == "lf"_L1 ? f.edited : u"{"_s);
			const auto expected = scenario == "visual"_L1 ? e.patcher().toJson() : e.rawText() + u'\n';
			e.save();
			f.barrier();
			const bool sent = scenario != "invalid"_L1 && scenario != "clean"_L1;
			QCOMPARE(f.calls(f.write), int(sent));
			QCOMPARE(f.saved.size(), int(sent));
			QCOMPARE(f.failed.size(), int(scenario == "invalid"_L1));
			QVERIFY(!e.isBusy());
			if(sent)
			{
				const auto request = f.fake.requests().at(f.fake.requests().size() - 2);
				QCOMPARE(request.value(u"content"_s).toString(), expected);
				QVERIFY(!request.contains(u"release_ids"_s) && !request.contains(u"expected_revision"_s));
			}
			return;
		}
		if(local)
		{
			f.load(f.base, {}, true);
			e.setRawText(f.edited);
		}
		else
			f.prepare(scenario == "error-discard"_L1, scenario == "equal"_L1);
		const auto previews = f.calls(f.preview);
		const bool sent = scenario.startsWith(u"sent-"_s);
		const bool reset = scenario.endsWith(u"reset"_s);
		const bool state = scenario.endsWith(u"state"_s);
		bool savingAtFailure = false;
		connect(&e, &Editor::saveFailed, &e, [&] { savingAtFailure = e.isSaving(); }, Qt::SingleShotConnection);
		const auto original = f.fake.onRequest;
		QList<QJsonObject> held;
		f.fake.onRequest = [&](const auto& request) {
			if(request.value(u"op"_s).toString() == f.write)
				held.append(request);
			else
				original(request);
		};
		int calls = 0;
		const auto interrupt = [&] {
			++calls;
			if(reset)
			{
				e.reset();
				e.open();
			}
			else if(state)
				f.connection.stateChanged(); // Isolate connection takeover from transport failure.
			else if(scenario == "roundtrip"_L1)
			{
				e.setRawText(f.edited + u'\n');
				e.setRawText(f.edited);
			}
			else if(scenario == "mode"_L1)
			{
				QVERIFY(e.setMode(u"visual"_s));
			}
			else if(scenario == "history"_L1)
				e.clearResetHistory();
			else
				e.discard();
		};
		if(!sent)
			connect(&e, scenario == "error-discard"_L1 ? &Editor::errorTextChanged : &Editor::busyStateChanged,
			        &e, interrupt, Qt::SingleShotConnection);
		e.save();
		f.barrier();
		f.fake.onRequest = original;
		if(sent)
		{
			QCOMPARE(held.size(), 1);
			interrupt();
			if(reset)
				QVERIFY(e.isLoading());
			if(reset || state)
			{
				// A late success for the former owner must not change the next Get's stub state.
				f.stub.m_activeRaw = f.edited;
				f.script.generation = 2;
				f.script.changes = {change(u"y"_s, u"Y"_s)};
				f.fake.respond(held.first(), f.stub.snapshot(f.file));
				f.stub.m_activeRaw = f.base;
				f.script.generation = 1;
				f.script.changes = {change(u"n"_s, u"N"_s), change(u"y"_s, u"Y"_s)};
			}
			else
			{
				original(held.first());
			}
			f.barrier();
		}
		QCOMPARE(calls, 1);
		QCOMPARE(f.calls(f.write), int(sent));
		QCOMPARE(f.calls(f.preview), previews);
		QCOMPARE(f.failed.size(), 1);
		if(!reset && !state)
		{
			QVERIFY(savingAtFailure);
		}
		QVERIFY(f.saved.isEmpty() && f.toast.isEmpty() && !e.isBusy());
		QCOMPARE(e.canEdit(), !state && (!sent || reset));
		if(state || (sent && !reset))
		{
			QVERIFY(!e.errorText().isEmpty());
			QCOMPARE(e.errorText().contains(u"unknown"_s), sent);
			return;
		}
		QVERIFY(e.errorText().isEmpty());
		if(reset || local || scenario.endsWith(u"discard"_s) || scenario == "equal"_L1)
		{
			QCOMPARE(e.rawText(), f.base);
			QVERIFY(!e.isDirty() && !e.canUndoReset() && !e.canRedoReset());
			f.prior = {};
		}
		QVERIFY(e.setMode(u"json"_s));
		e.setRawText(uR"({"n":1,"y":2,"x":7})"_s);
		f.saveDraft();
		QCOMPARE(f.failed.size(), 1);
		QCOMPARE(f.calls(f.write), int(sent) + 1);
	}

	// ok-rules/ok-integer/ok-payload test scope and token equality, not provenance:
	// with only Y, a new leaf absent in E would be added, not set. ok-segments lacks
	// intermediate parents (a hidden leaf delete would not erase them). ok-semantic
	// does not imply that a real splice rewrites unrelated tokens or formatting.
	void previewBodyUsesSentDraft_data()
	{
		scenarios({"new-missing", "new-value", "new-visible", "new-anonymous", "new-remove", "new-again",
		           "new-conflict", "new-unknown", "old-outside", "ok-retained", "ok-reveal", "ok-conflict",
		           "ok-conflict-hidden", "ok-unknown", "ok-null", "ok-false", "ok-zero", "ok-string", "ok-object",
		           "ok-array", "ok-segments", "new-segments", "new-array-index", "new-array-order", "ok-semantic",
		           "new-decimal", "new-rules", "ok-rules", "new-integer", "ok-integer", "new-payload", "ok-payload"});
	}

	void previewBodyUsesSentDraft()
	{
		QFETCH(QString, scenario);
		BodyFixture f;
		auto& s = f.script;
		const bool ok = scenario.startsWith(u"ok-"_s);
		const auto name = scenario.section(u'-', 1);
		if(name.startsWith(u"conflict"_s))
		{
			s.status = u"conflict"_s;
			auto blocker = withKind(pinAt({u"a"_s, u"n"_s}, u"A"_s), u"added"_s);
			blocker.insert(u"blocked"_s, true);
			f.load(uR"({"a":{"n":2},"old":1})"_s, {blocker, f.h});
			if(scenario == "ok-conflict"_L1)
				f.editor.setRawText(uR"({"a":{"n":2},"old":1,"x":3})"_s);
			const bool hidden = name == "conflict-hidden"_L1;
			s.preview = hidden ? uR"({"a":null,"new":1})"_s : uR"({"a":null,"new":1,"x":3})"_s;
			s.previewChanges = {hidden ? f.h : f.x};
			f.selectId(u"A"_s, {u"A"_s}, ok);
			return;
		}
		if(name == "unknown"_L1 || name == "again"_L1 || name == "outside"_L1)
		{
			if(name == "again"_L1)
			{
				f.reveal(u"3"_s);
				f.editor.setRawText(uR"({"x":4,"y":1})"_s);
				s.preview = uR"({"x":3,"y":1,"z":1})"_s;
				s.previewChanges = {f.x};
				f.selectId(u"K"_s, {u"Y"_s, u"K"_s}, false);
				return;
			}
			const bool outside = name == "outside"_L1;
			f.load(uR"({"y":2})"_s, {f.h, outside ? f.y : f.k});
			if(ok)
				f.editor.setRawText(uR"({"y":2,"x":3})"_s);
			s.preview = outside ? uR"({"y":1,"x":3})"_s : uR"({"y":2,"x":3,"z":1})"_s;
			s.previewChanges = {f.x};
			const auto id = outside ? u"Y"_s : u"K"_s;
			f.selectId(id, {id}, ok);
			return;
		}

		// Both positions under the picked root: sameOutside cannot decide these.
		const bool agent = name == "rules"_L1 || name == "payload"_L1;
		const bool integer = name == "integer"_L1;
		const bool visible = name == "visible"_L1 || name == "remove"_L1;
		const bool anonymous = name == "anonymous"_L1 || name == "array-index"_L1 || agent || integer;
		const auto root = agent ? u"agent"_s : integer ? u"mcp"_s : u"obj"_s;
		const auto key = integer ? u"timeout"_s : name == "rules"_L1 ? u"permission"_s : u"x"_s;
		const QStringList parent = agent || integer ? QStringList{root, u"a"_s} : QStringList{root};
		const auto y = pinAt(parent + QStringList{u"y"_s}, u"Y"_s);
		auto path = parent + QStringList{key};
		const bool segments = name == "segments"_L1;
		if(segments)
			path += QStringList{u"a.b"_s, u"/"_s, u""_s, u"0"_s};
		if(name == "array-index"_L1)
			path.append(u"0"_s);
		const auto text = [&](int n, const QString& value) {
			auto body = uR"({"y":%1)"_s.arg(n);
			if(!value.isEmpty())
				body += uR"(,"%1":%2)"_s.arg(key, value);
			body += u'}';
			if(parent.size() == 2)
				body = uR"({"a":%1})"_s.arg(body);
			return uR"({"%1":%2})"_s.arg(root, body);
		};
		const auto pin = pinAt(path, u"H"_s);
		const auto base = text(2, visible ? u"2"_s : QString());
		f.load(base, anonymous ? QJsonArray{y} : QJsonArray{visible ? pin : f.h, y});
		const QMap<QString, QString> values{{u"null"_s, u"null"_s}, {u"false"_s, u"false"_s}, {u"zero"_s, u"0"_s},
		                                   {u"string"_s, uR"("")"_s}, {u"object"_s, u"{}"_s}, {u"array"_s, u"[]"_s}};
		auto sent = values.value(name, u"3"_s);
		auto returned = sent;
		if(name == "missing"_L1 || name == "anonymous"_L1 || name == "visible"_L1)
			sent.clear();
		else if(name == "value"_L1)
			sent = u"4"_s;
		else if(name == "remove"_L1)
			returned.clear();
		else if(name == "retained"_L1)
			sent = returned = QString();
		else if(segments)
		{
			returned = uR"({"a.b":{"/":{"":{"0":false}}}})"_s;
			sent = ok ? returned : uR"({"a":{"b":{"/":{"":{"0":false}}}}})"_s;
		}
		else if(name == "array-index"_L1)
		{
			sent = u"[1]"_s;
			returned = uR"({"0":1})"_s;
		}
		else if(name == "array-order"_L1)
		{
			sent = u"[1,2]"_s;
			returned = u"[2,1]"_s;
		}
		else if(name == "semantic"_L1 || name == "rules"_L1)
		{
			sent = uR"({"a":1e1,"b":2})"_s;
			returned = scenario == "ok-rules"_L1 ? uR"({"a":10,"b":2})"_s : uR"({"b":2,"a":10})"_s;
		}
		else if(name == "decimal"_L1)
		{
			sent = u"0.10000000000000001"_s;
			returned = u"0.1"_s;
		}
		else if(integer || name == "payload"_L1)
		{
			sent = ok ? u"1.0"_s : u"1"_s;
			returned = integer && ok ? u"1e0"_s : u"1.0"_s;
		}
		f.editor.setRawText(text(2, sent));
		s.preview = text(1, returned);
		s.previewChanges = {anonymous ? pinAt(path, {}) : returned.isEmpty() ? f.h : pin};
		f.selectId(u"Y"_s, {u"Y"_s}, ok);
	}

	void resetPutKindEvidence_data()
	{
		scenarios({"new-pin-set", "new-pin-added", "new-pin-set-save", "new-pin-added-save", "ok-pin-set-null",
		           "ok-pin-added-save", "ok-pin-set-delete", "new-pin-added-delete", "new-pin-added-delete-save",
		           "ok-pin-added-omit", "ok-pin-added-omit-save", "old-pin-set-same", "new-set", "new-added",
		           "new-set-save", "new-added-save", "new-public", "new-public-save", "ok-added-rehide",
		           "ok-added-edit", "ok-set-edit-save", "new-hide", "new-omit", "new-undo", "new-redo", "new-fork",
		           "new-trim", "new-discard", "ok-read", "ok-cancel", "ok-late", "new-confirm", "ok-confirm", "ok-fresh-id"});
	}

	void resetPutKindEvidence()
	{
		QFETCH(QString, scenario);
		BodyFixture f;
		auto& e = f.editor;
		auto& s = f.script;
		const bool ok = scenario.startsWith(u"ok-"_s);
		const bool added = scenario.contains(u"-added"_s);
		const bool save = scenario.endsWith(u"-save"_s);
		const auto kind = added ? u"added"_s : u"set"_s;
		const auto flip = added ? u"set"_s : u"added"_s;
		if(scenario.contains(u"-pin-"_s))
		{
			const auto n = change(u"n"_s, u"X"_s);
			f.load(uR"({"n":2,"y":2})"_s, {withKind(n, kind), f.y});
			if(scenario == "old-pin-set-same"_L1)
			{
				f.receipt({withKind(n, flip), f.y}, false, true);
				return;
			}
			const bool omit = scenario.contains(u"-omit"_s);
			const bool remove = scenario.contains(u"-delete"_s);
			const auto value = scenario.endsWith(u"-null"_s) ? u"null"_s : u"3"_s;
			const auto prefix = omit || remove ? u"{"_s : uR"({"n":%1,)"_s.arg(value);
			e.setRawText(prefix + uR"("y":2})"_s);
			QJsonArray rows;
			if(!omit)
				rows.append(remove ? hiddenChange(u"X"_s) : withKind(n, ok ? kind : flip));
			if(save)
			{
				rows.append(f.y);
				f.receipt(rows, ok);
				return;
			}
			s.preview = prefix + uR"("y":1})"_s;
			s.previewChanges = rows;
			f.selectId(u"Y"_s, {u"Y"_s}, ok);
			return;
		}
		if(scenario.endsWith(u"confirm"_s) || scenario == "ok-cancel"_L1 || scenario == "ok-late"_L1)
		{
			const auto draft = uR"({"agent":{"a":{"can_spawn":false}},"x":3,"y":2})"_s;
			f.load(uR"({"agent":{"a":{"can_spawn":false}},"y":2})"_s, {f.spawn, f.k, f.h, f.y});
			e.setRawText(draft);
			s.preview = uR"({"agent":{"a":{"spawn":true}},"x":3,"y":2})"_s;
			s.previewChanges = {f.x, f.y};
			const QJsonArray pair{u"A"_s, u"K"_s};
			const bool confirmed = scenario.endsWith(u"confirm"_s);
			if(scenario == "ok-late"_L1)
			{
				const auto target = f.pick(u"A"_s);
				f.checkTarget(target, {u"A"_s});
				f.stub.m_holdPreview = true;
				s.previewRelease = pair;
				const auto before = f.fake.requests().size();
				const auto previews = f.calls(f.previewOp), saves = f.calls(f.saveOp);
				e.resetOverrides(target, false);
				QTRY_VERIFY(f.stub.m_heldPreview);
				const auto held = *f.stub.m_heldPreview;
				QCOMPARE(f.calls(f.previewOp), 1);
				QCOMPARE(held.value(u"expected_revision"_s).toString(), f.stub.revision(f.file));
				QCOMPARE(held.value(u"target"_s).toObject().value(u"draft_paths"_s), QJsonValue(QJsonArray{}));
				QCOMPARE(held.value(u"content"_s).toString(), draft);
				QCOMPARE(held.value(u"release_ids"_s), QJsonValue(QJsonArray{}));
				QCOMPARE(held.value(u"target"_s).toObject().value(u"ids"_s).toArray(), QJsonArray{u"A"_s});
				e.discard();
				f.stub.releasePreview();
				QTRY_VERIFY(!e.isLoading());
				QVERIFY(!e.canUndoReset() && e.resetReview().isEmpty() && !e.isDirty());
				f.checkPreviewArrival(before, previews, saves, 1);
				e.setRawText(draft);
			}
			else
				f.question(pair, confirmed);
			s.preview = confirmed ? uR"({"agent":{"a":{"spawn":true}},"x":3,"y":1})"_s
			                      : uR"({"agent":{"a":{"can_spawn":false}},"x":3,"y":1})"_s;
			const auto row = scenario == "ok-confirm"_L1 ? f.x : withKind(f.x, u"added"_s);
			s.previewChanges = confirmed ? QJsonArray{row} : QJsonArray{f.spawn, f.k, row};
			f.selectId(u"Y"_s, confirmed ? QJsonArray{u"A"_s, u"K"_s, u"Y"_s} : QJsonArray{u"Y"_s}, ok);
			return;
		}

		const bool disclosed = scenario.contains(u"-public"_s);
		const auto key = disclosed ? u"model"_s : u"x"_s;
		const auto put = change(key, u"H"_s);
		const auto text = [&](int x, int y) { return uR"({"%1":%2,"y":%3})"_s.arg(key).arg(x).arg(y); };
		f.load(uR"({"y":2})"_s, {disclosed ? withKind(put, u"removed"_s) : f.h, f.k, f.y});
		e.setRawText(text(3, 2));
		s.preview = text(3, 1);
		s.previewChanges = {withKind(put, kind), f.k};
		f.selectId(u"Y"_s, {u"Y"_s});
		if(scenario == "ok-fresh-id"_L1)
		{
			e.setRawText(text(3, 7));
			f.receipt({put, f.k, change(u"y"_s, u"F"_s)}, true);
			f.checkTarget(f.pick(u"F"_s), {u"F"_s});
			QVERIFY(f.pick(u"Y"_s).isEmpty());
			return;
		}
		const bool edit = scenario.contains(u"-edit"_s);
		if(edit)
			e.setRawText(text(4, 1));
		const auto row = withKind(put, edit ? kind : flip);
		if(save)
		{
			f.receipt({row, f.k}, ok);
			return;
		}
		if(scenario == "ok-added-rehide"_L1)
		{
			e.setRawText(uR"({"y":1})"_s);
			s.preview = uR"({"y":1,"z":1})"_s;
			s.previewChanges = {f.h};
			f.selectId(u"K"_s, {u"Y"_s, u"K"_s});
			return;
		}
		if(scenario == "new-hide"_L1 || scenario == "new-omit"_L1 || scenario == "new-trim"_L1)
		{
			const bool omit = scenario == "new-omit"_L1;
			for(int i = 0; i < (scenario == "new-trim"_L1 ? 13 : 1); ++i)
			{
				e.setRawText(omit ? text(1, 3) : uR"({"y":3})"_s);
				s.preview = omit ? text(1, 1) : uR"({"y":1})"_s;
				s.previewChanges = omit ? QJsonArray{f.k} : QJsonArray{f.h, f.k};
				f.selectDraft({u"y"_s}, {u"Y"_s}, true);
			}
			e.setRawText(text(4, 1));
		}
		const bool rewind = scenario == "new-undo"_L1 || scenario == "new-fork"_L1;
		const bool discard = scenario == "new-discard"_L1 || scenario == "ok-read"_L1;
		if(rewind || scenario == "new-redo"_L1)
		{
			e.undoReset(false);
			QCOMPARE(e.rawText(), text(3, 2));
			if(!rewind)
				e.undoReset(true);
			else if(scenario == "new-fork"_L1)
				e.setRawText(text(4, 2));
		}
		if(discard)
		{
			e.discard();
			if(scenario == "ok-read"_L1)
			{
				++s.generation;
				e.open();
				QTRY_VERIFY(e.canEdit() && !e.isBusy());
				QVERIFY(e.setMode(u"json"_s));
			}
			e.setRawText(text(4, 2));
		}
		const bool first = rewind || discard;
		if(first)
			f.prior = {};
		s.preview = e.rawText();
		s.preview.insert(1, uR"("z":1,)"_s);
		s.previewChanges = first ? QJsonArray{row, f.y} : QJsonArray{row};
		f.selectId(u"K"_s, first ? QJsonArray{u"K"_s} : QJsonArray{u"Y"_s, u"K"_s}, ok);
	}

	void resetResultPatchIsIndependent_data()
	{
		scenarios({"new-scalar", "new-scalar-save", "ok-parent", "ok-parent-save", "new-alone", "new-alone-save",
		           "ok-public-missing-parent", "ok-hidden-missing-parent", "ok-fresh-leaf-save", "new-fresh-missing-save",
		           "new-array", "new-empty", "new-empty-reverse", "new-empty-save", "new-empty-reverse-save",
		           "ok-empty-only", "ok-missing", "new-two", "new-two-reverse", "new-two-save", "new-two-reverse-save",
		           "new-equal", "old-duplicate", "new-duplicate-save", "new-known-save", "ok-unknown-save", "ok-releaf-save",
		           "ok-atomic-save", "ok-alias-save", "new-rule", "new-rule-save", "new-model", "new-model-save",
		           "ok-model-clear", "ok-model-clear-save", "new-retry", "new-retry-save", "ok-retry-clear", "ok-retry-clear-save",
		           "ok-case", "new-case-clear", "ok-dot-save", "new-dot-clear-save", "new-fresh-clear-save", "ok-fresh-save",
		           "ok-dynamic", "new-invisible", "ok-unreported", "ok-prior-4096", "new-prior-4097", "ok-rows-4096",
		           "new-rows-4097", "ok-depth-64", "new-depth-65", "ok-depth-64-save", "new-depth-65-save"});
	}

	void resetResultPatchIsIndependent()
	{
		QFETCH(QString, scenario);
		BodyFixture f;
		auto& e = f.editor;
		const auto checkRows = [&](const QString& raw, bool dirty, const QJsonArray& rows) {
			QCOMPARE(e.rawText(), raw);
			QCOMPARE(e.isDirty(), dirty);
			QVERIFY(e.errorText().isEmpty() && e.resetReview().isEmpty());
			const auto marks = e.subscriptionChanges();
			QCOMPARE(marks.size(), rows.size());
			for(qsizetype i = 0; i < rows.size(); ++i)
			{
				const auto expected = rows.at(i).toObject();
				const auto mark = marks.at(i).toMap();
				QCOMPARE(mark.value(u"path"_s).toStringList(), expected.value(u"path"_s).toVariant().toStringList());
				QVERIFY(mark.contains(u"path"_s));
				QCOMPARE(mark.value(u"kind"_s).toString(), expected.value(u"kind"_s).toString());
				QCOMPARE(mark.value(u"blocked"_s), QVariant(false));
				const auto id = expected.value(u"id"_s).toString();
				const auto target = f.pick(id);
				QVERIFY(target.value(u"available"_s).toBool());
				f.checkTarget(target, {id});
				QCOMPARE(mark.value(u"target"_s).toMap(), target);
			}
		};
		if(scenario == "ok-public-missing-parent"_L1 || scenario == "ok-hidden-missing-parent"_L1)
		{
			// Delete only the leaf, pin y (and z), then refresh away the parent.
			// The saved Remove survives even though its ancestor is absent.
			const bool hidden = scenario == "ok-hidden-missing-parent"_L1;
			const auto u = withKind(pinAt({u"retry"_s, u"max_delay"_s}, u"U"_s), u"removed"_s);
			const auto z = change(u"z"_s, u"Z"_s);
			const auto base = hidden ? uR"({"y":2,"z":2})"_s : uR"({"y":2})"_s;
			const auto initial = hidden ? QJsonArray{f.h, f.y, z} : QJsonArray{u, f.y};
			f.load(base, initial);
			checkRows(base, false, initial);
			if(hidden)
			{
				// Learn H by adoption. The next anchor uses retained S, not this Put.
				const auto draft = uR"({"y":2,"z":2,"obj":{"n":3}})"_s;
				e.setRawText(draft);
				QCOMPARE(e.rawText(), draft);
				QVERIFY(e.isDirty() && e.resetReview().isEmpty());
				f.script.preview = uR"({"y":1,"z":2,"obj":{"n":3}})"_s;
				f.script.previewChanges = {withKind(pinAt({u"obj"_s, u"n"_s}, u"H"_s), u"added"_s), z};
				f.selectId(u"Y"_s, {u"Y"_s});
				checkRows(f.script.preview, true, f.script.previewChanges);
				e.setRawText(uR"({"y":1,"z":2})"_s);
				QCOMPARE(e.rawText(), uR"({"y":1,"z":2})"_s);
				QVERIFY(e.isDirty() && e.resetReview().isEmpty());
			}
			const QJsonArray remaining{hidden ? f.h : u};
			f.script.preview = hidden ? uR"({"y":1,"z":1})"_s : uR"({"y":1})"_s;
			f.script.previewChanges = remaining;
			if(hidden)
				f.selectId(u"Z"_s, {u"Y"_s, u"Z"_s});
			else
				f.selectId(u"Y"_s, {u"Y"_s});
			checkRows(f.script.preview, true, remaining);
			QVERIFY(e.isDirty());
			f.receipt(remaining, true);
			checkRows(f.script.preview, false, remaining);
			return;
		}
		if(scenario == "ok-fresh-leaf-save"_L1 || scenario == "new-fresh-missing-save"_L1)
		{
			const bool valid = scenario == "ok-fresh-leaf-save"_L1;
			const auto base = uR"({"obj":{}})"_s;
			const auto draft = uR"({"obj":{"n":3}})"_s;
			f.load(base, {});
			checkRows(base, false, {});
			e.setRawText(draft);
			QCOMPARE(e.rawText(), draft);
			QVERIFY(e.isDirty() && e.resetReview().isEmpty());
			QCOMPARE(f.calls(f.previewOp), 0);
			const QStringList path{u"obj"_s, valid ? u"n"_s : u"m"_s};
			const QJsonArray rows{withKind(pinAt(path, u"F"_s), u"added"_s)};
			if(valid)
			{
				f.receipt(rows, true);
				checkRows(draft, false, rows);
			}
			else
			{
				QString failure;
				const auto listener = connect(&e, &Editor::saveFailed, &e, [&] { failure = e.errorText(); });
				f.receipt(rows, false);
				disconnect(listener);
				QCOMPARE(failure, u"Save outcome unknown. Keep a copy and reload before retrying."_s);
				checkRows(base, false, {});
			}
			QCOMPARE(f.calls(f.previewOp), 0);
			return;
		}
		const bool ok = scenario.startsWith(u"ok-"_s);
		const bool save = scenario.endsWith(u"-save"_s);
		const auto name = scenario.section(u'-', 1, 1);
		const auto x = pinAt({u"obj"_s, u"n"_s}, u"X"_s);
		const auto removed = hiddenChange(u"X"_s);
		const auto parent = change(u"obj"_s, save ? u"F"_s : QString());
		if(name == "prior"_L1 || name == "rows"_L1)
		{
			// Isolate the two budgets: many saved IDs vs many *fresh* receipt IDs.
			// Direct Save, unlike Web's shape-only ok-rows-4096 with another pending Y.
			const bool prior = name == "prior"_L1;
			QJsonArray many;
			QJsonObject flat;
			for(int i = 0; i < (ok ? 4096 : 4097); ++i)
			{
				const auto key = QString::number(i);
				many.append(withKind(change(key, key), u"added"_s));
				flat.insert(key, 2);
			}
			const auto raw = QString::fromUtf8(QJsonDocument(flat).toJson(QJsonDocument::Compact));
			f.load(prior ? raw : u"{}"_s, prior ? many : QJsonArray{});
			f.editor.setRawText(prior ? u"{}"_s : raw);
			f.receipt(prior ? QJsonArray{} : many, ok);
			return;
		}
		if(name == "known"_L1)
		{
			f.load(uR"({"obj":{},"y":2})"_s, {f.h, f.y});
			f.editor.setRawText(uR"({"obj":{"n":3},"y":2})"_s);
			f.script.preview = uR"({"obj":{"n":3},"y":1})"_s;
			f.script.previewChanges = {pinAt({u"obj"_s, u"n"_s}, u"H"_s)};
			f.selectId(u"Y"_s, {u"Y"_s});
			f.editor.setRawText(uR"({"obj":{},"y":1})"_s);
			f.receipt({f.h, parent}, false);
			return;
		}
		// ok-missing only checks a known Remove under an absent parent. Unlike
		// ok-empty-only (obj still {}), dropping obj cannot copy the old child Put X:
		// the diff would remove obj itself without X, not preserve a child tombstone.
		// Fragments include the comma before y. Save keeps y; Preview selects only Y.
		auto base = uR"("obj":{"n":2},)"_s;
		auto body = uR"("obj":3,)"_s;
		QJsonArray old{x}, rows{removed, parent};
		if(name == "depth"_L1)
		{
			old = {};
			base.clear();
			QStringList path;
			QString node = u"1"_s;
			for(int i = 0; i < (ok ? 64 : 65); ++i)
			{
				path.append(u"k"_s);
				node = uR"({"k":%1})"_s.arg(node);
			}
			body = node.mid(1, node.size() - 2) + u',';
			rows = {withKind(pinAt(path, save ? u"F"_s : QString()), u"added"_s)};
		}
		else if(name == "parent"_L1 || name == "unknown"_L1)
		{
			rows = {parent};
			if(name == "unknown"_L1)
			{
				old = {f.h};
				rows.append(f.h);
			}
		}
		else if(name == "alone"_L1 || name == "array"_L1 || name == "missing"_L1)
		{
			rows = {removed};
			if(name == "missing"_L1)
				body.clear();
			if(name == "array"_L1)
				body = uR"("obj":[],)"_s;
		}
		else if(name == "empty"_L1 || name == "equal"_L1)
		{
			body = uR"("obj":{},)"_s;
			if(scenario == "ok-empty-only"_L1)
				rows = {removed};
			if(name == "equal"_L1)
				rows = {removed, withKind(pinAt({u"obj"_s, u"n"_s}, {}), u"removed"_s)};
		}
		else if(name == "two"_L1 || name == "duplicate"_L1)
		{
			body = uR"("obj":{"n":3},)"_s;
			rows = {x, name == "two"_L1 ? parent : pinAt({u"obj"_s, u"n"_s}, save ? u"F"_s : QString())};
		}
		else if(name == "rule"_L1 || name == "releaf"_L1)
		{
			const bool rule = name == "rule"_L1;
			const auto key = rule ? u"permission"_s : u"retry"_s;
			base.clear();
			old = {withKind(change(key, u"U"_s), u"removed"_s)};
			body = uR"("%1":{"max_delay":2},)"_s.arg(key);
			rows = {pinAt({key, u"max_delay"_s}, save ? u"F"_s : QString())};
		}
		else if(name == "atomic"_L1)
		{
			old = {parent};
			body = uR"("obj":{"n":3},)"_s;
			rows = {parent};
		}
		else if(name == "alias"_L1)
		{
			base = uR"("agent":{"a":{"spawn":true}},)"_s;
			body = uR"("agent":{"a":{"can_spawn":false}},)"_s;
			old = {pinAt({u"agent"_s, u"a"_s, u"spawn"_s}, u"X"_s)};
			rows = {removed, f.spawn};
		}
		else if(name == "dynamic"_L1 || name == "invisible"_L1 || name == "unreported"_L1 || name == "fresh"_L1)
		{
			base = name == "invisible"_L1 ? QString() : uR"("x":1,)"_s;
			old = {};
			body.clear();
			rows = {withKind(change(u"x"_s, save ? u"F"_s : QString()), u"removed"_s)};
			if(scenario == "ok-fresh-save"_L1)
				rows = {hiddenChange(u"F"_s)};
			if(name == "unreported"_L1)
				rows = {};
		}
		else if(name != "scalar"_L1)
		{
			const auto key = name == "case"_L1 ? u"Model"_s : name == "dot"_L1 ? u"retry.max_delay"_s : name;
			const bool retry = name == "retry"_L1;
			const auto put = retry ? pinAt({key, u"max_delay"_s}, u"X"_s) : change(key, u"X"_s);
			base = retry ? uR"("retry":{"max_delay":2},)"_s : uR"("%1":2,)"_s.arg(key);
			body = retry ? uR"("retry":{},)"_s : QString();
			old = {put};
			rows = {scenario.contains(u"-clear"_s) ? withKind(put, u"removed"_s) : removed};
		}
		if(scenario.contains(u"-reverse"_s))
			rows.prepend(rows.takeAt(1));
		old.append(f.y);
		f.load(uR"({%1"y":2})"_s.arg(base), old);
		f.editor.setRawText(uR"({%1"y":2})"_s.arg(body));
		if(save)
		{
			rows.append(f.y);
			f.receipt(rows, ok);
			return;
		}
		f.script.preview = uR"({%1"y":1})"_s.arg(body);
		f.script.previewChanges = rows;
		f.selectId(u"Y"_s, {u"Y"_s}, ok);
	}

	void resetTargetCannotLeaveOperations_data()
	{
		scenarios({"new-root", "new-root-after", "ok-root", "ok-root-after", "ok-root-no-row", "ok-suffix",
		           "ok-edited-sibling", "ok-edited-other-parent",
		           "ok-opaque", "new-equal", "new-ancestor", "new-child", "new-draft", "new-rules", "new-alias",
		           "new-known", "ok-sibling", "ok-other-parent", "ok-released", "old-returned-id"});
	}

	void resetTargetCannotLeaveOperations()
	{
		QFETCH(QString, scenario);
		BodyFixture f;
		auto& s = f.script;
		if(scenario == "ok-edited-sibling"_L1 || scenario == "ok-edited-other-parent"_L1)
		{
			// Upstream caught up with Y. Edit just the other existing leaf.
			const bool sibling = scenario == "ok-edited-sibling"_L1;
			const auto base = sibling ? uR"({"obj":{"y":2,"x":1}})"_s : uR"({"obj":{"y":2},"other":{"y":1}})"_s;
			const auto draft = sibling ? uR"({"obj":{"y":2,"x":3}})"_s : uR"({"obj":{"y":2},"other":{"y":3}})"_s;
			const auto path = sibling ? QStringList{u"obj"_s, u"x"_s} : QStringList{u"other"_s, u"y"_s};
			auto& e = f.editor;
			f.load(base, {pinAt({u"obj"_s, u"y"_s}, u"Y"_s)});
			QCOMPARE(e.rawText(), base);
			QVERIFY(!e.isDirty() && e.resetReview().isEmpty());
			e.setRawText(draft);
			QCOMPARE(e.rawText(), draft);
			QVERIFY(e.isDirty() && e.resetReview().isEmpty());
			s.preview = draft;
			s.previewChanges = {pinAt(path, {})};
			f.selectId(u"Y"_s, {u"Y"_s});
			QCOMPARE(e.rawText(), draft);
			QVERIFY(e.isDirty() && e.errorText().isEmpty() && e.resetReview().isEmpty());
			const auto marks = e.subscriptionChanges();
			QCOMPARE(marks.size(), 1);
			const auto mark = marks.first().toMap();
			QCOMPARE(mark.value(u"path"_s).toStringList(), path);
			QCOMPARE(mark.value(u"kind"_s).toString(), u"set"_s);
			QCOMPARE(mark.value(u"blocked"_s), QVariant(false));
			f.checkTarget(mark.value(u"target"_s).toMap(), {}, {QVariant(path)});
			s.preview = base;
			s.previewChanges = {};
			f.selectDraft(path, {u"Y"_s}, true);
			QCOMPARE(e.rawText(), base);
			QVERIFY(e.isDirty() && e.subscriptionChanges().isEmpty());
			QVERIFY(e.errorText().isEmpty() && e.resetReview().isEmpty());
			f.receipt({}, true);
			QCOMPARE(e.rawText(), base);
			QVERIFY(e.subscriptionChanges().isEmpty() && e.resetReview().isEmpty());
			return;
		}
		const bool ok = scenario.startsWith(u"ok-"_s);
		const auto c = withKind(pinAt(f.root + QStringList{u"c"_s}, {}), u"added"_s);
		// C4 preserves the supplied [A,H,B,Y] -> [Y,A,H,B]. A fresh Model diff
		// visits reasoning.a/b together before thinking: [A,B,H,Y] -> [Y,A,B,H].
		// Append hits in actual Get order, not button order or a new sort.
		if(scenario.contains(u"-root"_s))
		{
			const bool after = scenario.endsWith(u"-after"_s);
			const auto base = uR"("reasoning":{"a":2,"b":2})"_s;
			const auto extra = after ? uR"(,"y":1)"_s : QString();
			QJsonArray marks{f.a, f.h, f.b};
			if(after)
				marks.append(f.y);
			f.load(f.shell(base, after ? uR"(,"y":2)"_s : QString()), marks);
			if(after)
			{
				s.preview = f.shell(base, extra);
				s.previewChanges = {f.a, f.h, f.b};
				f.selectId(u"Y"_s, {u"Y"_s});
			}
			if(!ok || scenario == "ok-root-no-row"_L1)
				f.editor.setRawText(f.shell(uR"("reasoning":{"a":2,"b":2,"c":9})"_s, extra));
			s.preview = f.shell(ok ? uR"("reasoning":{"a":1,"b":1})"_s : uR"("reasoning":{"a":1,"b":1,"c":9})"_s, extra);
			s.previewChanges = ok ? QJsonArray{} : QJsonArray{c};
			QJsonArray ids{u"A"_s, u"H"_s, u"B"_s};
			if(after)
				ids.prepend(u"Y"_s);
			f.selectId(u"H"_s, ids, ok, ok ? 2 : 0);
			if(ok)
				f.receipt({}, true);
			return;
		}
		// ok-suffix is a structural reverse-suffix probe only: E lacks provider;
		// thinking.b as H would conflict with the first reasoning.b writer B.
		if(scenario == "ok-suffix"_L1)
		{
			// No original writer. Establish B by real adoption. Live c closes
			// the root, not thinking.b, as a possible interpretation of H.
			f.load(uR"({"y":2})"_s, {hiddenChange(u"B"_s), f.h, f.y});
			const auto fields = uR"("reasoning":{"b":2,"c":9})"_s;
			f.editor.setRawText(f.shell(fields, uR"(,"y":2)"_s));
			s.preview = f.shell(fields, uR"(,"y":1)"_s);
			s.previewChanges = {f.b, f.h, c};
			f.selectId(u"Y"_s, {u"Y"_s});
			s.preview = f.shell(uR"("reasoning":{"c":9})"_s, uR"(,"y":1)"_s);
			s.previewChanges = {c};
			f.selectId(u"H"_s, {u"Y"_s, u"B"_s, u"H"_s}, true, 1);
			return;
		}
		if(scenario == "ok-opaque"_L1)
		{
			f.load(u"{}"_s, {f.h, f.k});
			s.preview = u"{}"_s;
			f.selectId(u"K"_s, {u"H"_s, u"K"_s}, true, 1, 1);
			return;
		}
		if(scenario == "new-known"_L1)
		{
			f.reveal(u"3"_s);
			s.previewChanges = {change(u"x"_s), f.k};
			f.selectId(u"H"_s, {u"Y"_s, u"H"_s}, false);
			return;
		}
		if(scenario == "ok-released"_L1)
		{
			const auto z = change(u"z"_s, u"Z"_s);
			f.load(uR"({"y":2,"z":2})"_s, {z, f.y});
			s.preview = uR"({"y":1,"z":2})"_s;
			s.previewChanges = {z};
			f.selectId(u"Y"_s, {u"Y"_s});
			f.editor.setRawText(uR"({"y":3,"z":2})"_s);
			s.preview = uR"({"y":3,"z":1})"_s;
			s.previewChanges = {change(u"y"_s)};
			f.selectId(u"Z"_s, {u"Y"_s, u"Z"_s});
			f.receipt({change(u"y"_s, u"F"_s)}, true);
			return;
		}
		// ok-sibling/ok-other-parent only test incomparable paths: with E=D and
		// only Y, copying the root then filtering Y would leave no anonymous set.
		QStringList target{u"obj"_s, u"y"_s};
		auto live = target;
		auto draft = uR"({"obj":{"y":2}})"_s;
		if(scenario == "new-ancestor"_L1)
			live.removeLast();
		else if(scenario == "new-child"_L1)
			target.removeLast();
		else if(scenario == "new-alias"_L1)
		{
			target = {u"agent"_s, u"a"_s, u"spawn"_s};
			live = {u"agent"_s, u"a"_s, u"can_spawn"_s};
			draft = uR"({"agent":{"a":{"can_spawn":false}}})"_s;
		}
		else if(scenario == "new-rules"_L1)
		{
			target = live = QStringList{u"tools"_s};
			draft = uR"({"tools":{"a":true}})"_s;
		}
		else if(scenario == "ok-sibling"_L1)
		{
			live.last() = u"x"_s;
			draft = uR"({"obj":{"y":2,"x":3}})"_s;
		}
		else if(scenario == "ok-other-parent"_L1)
		{
			live.first() = u"other"_s;
			draft = uR"({"obj":{"y":2},"other":{"y":3}})"_s;
		}
		s.preview = draft;
		s.previewChanges = {pinAt(live, scenario == "old-returned-id"_L1 ? u"Y"_s : QString())};
		if(scenario == "new-draft"_L1)
		{
			f.load(uR"({"obj":{"y":1}})"_s, {});
			f.editor.setRawText(draft);
			f.selectDraft(target, {}, false);
			return;
		}
		const bool alias = scenario == "new-alias"_L1;
		f.load(alias ? uR"({"agent":{"a":{"spawn":true}}})"_s : draft, {pinAt(target, u"Y"_s)});
		if(alias)
			f.editor.setRawText(draft);
		f.selectId(u"Y"_s, {u"Y"_s}, ok);
	}

	void conflictSaveNeedsReleases_data()
	{
		scenarios({"new-blocked", "new-no-blocker", "new-empty", "new-undo", "old-same", "old-preview-empty",
		           "ok-preview", "ok-reedit", "ok-ready", "ok-equal", "ok-refusal", "ok-legacy-get"});
	}

	void conflictSaveNeedsReleases()
	{
		QFETCH(QString, scenario);
		BodyFixture f;
		auto& e = f.editor;
		auto& s = f.script;
		const auto mine = withKind(change(u"mine"_s, u"F"_s), u"added"_s);
		// Empty/no-blocker conflicts are synthetic, not refresh histories.
		// ok-refusal injects a protocol rejection; ok-legacy-get starts after Legacy.
		if(scenario == "ok-legacy-get"_L1)
		{
			// Snapshot *after* a direct Legacy Save released A. No client R to reconstruct.
			f.load(f.shell(uR"("reasoning":{"a":1,"b":2})"_s), {f.h, f.b});
			s.preview = f.shell(uR"("reasoning":{"a":1,"b":1})"_s);
			f.selectId(u"H"_s, {u"H"_s, u"B"_s}, true, 1);
			f.receipt({}, true);
			return;
		}
		if(scenario != "ok-ready"_L1)
			s.status = u"conflict"_s;
		if(scenario == "new-no-blocker"_L1 || scenario == "ok-equal"_L1)
		{
			f.load(uR"({"y":2})"_s, {f.y});
			if(scenario == "ok-equal"_L1)
			{
				s.preview = f.stub.m_activeRaw;
				f.selectId(u"Y"_s, {u"Y"_s});
				QVERIFY(e.isDirty());
				f.receipt({}, true);
			}
			else
			{
				e.setRawText(uR"({"y":2,"mine":9})"_s);
				f.receipt({f.y, mine}, false);
			}
			return;
		}
		if(scenario == "new-empty"_L1 || scenario == "ok-ready"_L1 || scenario.startsWith(u"old-"_s))
		{
			f.load(u"{}"_s, {});
			if(scenario == "old-same"_L1)
			{
				f.receipt({}, false, true);
				return;
			}
			e.setRawText(uR"({"mine":9})"_s);
			if(scenario == "old-preview-empty"_L1)
			{
				s.preview = u"{}"_s;
				f.selectDraft({u"mine"_s}, {}, false);
				return;
			}
			f.receipt({mine}, scenario == "ok-ready"_L1);
			return;
		}
		auto a = withKind(pinAt({u"a"_s, u"n"_s}, u"A"_s), u"added"_s);
		a.insert(u"blocked"_s, true);
		f.load(uR"({"a":{"n":2},"old":1})"_s, {a, f.h});
		const auto draft = uR"({"a":{"n":2},"old":1,"mine":9})"_s;
		e.setRawText(draft);
		if(scenario == "new-blocked"_L1)
		{
			f.receipt({f.h, mine}, false);
			return;
		}
		const bool refused = scenario == "ok-refusal"_L1;
		QSignalSpy failed(&e, &Editor::saveFailed);
		QSignalSpy saved(&e, &Editor::saved);
		if(refused)
		{
			const auto answer = f.fake.onRequest;
			const auto restore = qScopeGuard([&] { f.fake.onRequest = answer; });
			f.fake.onRequest = [&](const QJsonObject& r) { f.fake.fail(r, u"refused"_s, u"config_conflict"_s); };
			e.save();
			QTRY_COMPARE(f.calls(f.saveOp), 1);
			QTRY_COMPARE(failed.size(), 1);
			const auto request = f.fake.requests().last();
			QCOMPARE(request.value(u"content"_s).toString(), draft);
			QCOMPARE(request.value(u"expected_revision"_s).toString(), f.stub.revision(f.file));
			QVERIFY(!request.contains(u"release_ids"_s));
			QVERIFY(e.canEdit() && !e.isBusy() && saved.isEmpty());
			QCOMPARE(e.rawText(), draft);
		}
		s.preview = uR"({"a":null,"new":1,"mine":9})"_s;
		s.previewChanges = {f.h, withKind(change(u"mine"_s), u"added"_s)};
		if(refused)
		{
			const auto target = f.pick(u"A"_s);
			f.checkTarget(target, {u"A"_s});
			const auto before = f.fake.requests().size();
			const auto previews = f.calls(f.previewOp), saves = f.calls(f.saveOp);
			f.adopt(target, {u"A"_s});
			f.checkPreviewArrival(before, previews, saves, 1);
			s.savedChanges = QJsonArray{f.h, mine};
			s.status = u"ready"_s;
			e.save();
			QTRY_COMPARE(f.calls(f.saveOp), 2);
			QTRY_COMPARE(saved.size(), 1);
			const auto request = f.fake.requests().last();
			QCOMPARE(request.value(u"content"_s).toString(), s.preview);
			QCOMPARE(request.value(u"release_ids"_s).toArray(), QJsonArray{u"A"_s});
			QCOMPARE(failed.size(), 1);
			return;
		}
		f.selectId(u"A"_s, {u"A"_s});
		const bool undo = scenario == "new-undo"_L1;
		if(undo)
		{
			e.undoReset(false);
			QCOMPARE(e.rawText(), draft);
			QCOMPARE(e.editStatus(), u"conflict"_s);
			f.prior = {};
		}
		else if(scenario == "ok-reedit"_L1)
			e.setRawText(uR"({"a":null,"new":1,"mine":7})"_s);
		f.receipt({f.h, mine}, !undo);
	}

	void resetBodyKeepsHistory_data()
	{
		scenarios({"new-preview", "new-save", "ok-zero", "ok-one", "ok-two", "ok-cancel", "ok-confirm", "ok-stale-ticket"});
	}

	void resetBodyKeepsHistory()
	{
		QFETCH(QString, scenario);
		BodyFixture f;
		auto& e = f.editor;
		auto& s = f.script;
		const auto check = [&](bool redo, const QString& raw, const QVariantList& marks, int start, int end, bool left, bool right) {
			QSignalSpy replaced(&e, &Editor::draftReplaced);
			e.undoReset(redo);
			QCOMPARE(replaced.size(), 1);
			QCOMPARE(replaced.first(), (QVariantList{start, end}));
			QCOMPARE(e.rawText(), raw);
			QCOMPARE(e.mode(), u"json"_s);
			QCOMPARE(e.subscriptionChanges(), marks);
			QCOMPARE(e.canUndoReset(), left);
			QCOMPARE(e.canRedoReset(), right);
		};
		if(scenario == "ok-cancel"_L1 || scenario == "ok-confirm"_L1 || scenario == "ok-stale-ticket"_L1)
		{
			const auto p = change(u"p"_s, u"P"_s);
			const auto q = change(u"q"_s, u"Q"_s);
			f.load(uR"({"agent":{"a":{"can_spawn":false}},"y":2,"p":2,"q":2})"_s, {f.spawn, f.k, f.h, f.y, p, q});
			const auto raw = uR"({"agent":{"a":{"can_spawn":false}},"x":3,"y":2,"p":%1,"q":%2})"_s;
			e.setRawText(raw.arg(2).arg(2));
			e.setDraftSelection(1, 2);
			s.preview = raw.arg(1).arg(2);
			s.previewChanges = {f.spawn, f.k, f.x, f.y, q};
			f.selectId(u"P"_s, {u"P"_s});
			const auto one = e.subscriptionChanges();
			e.setDraftSelection(3, 4);
			s.preview = raw.arg(1).arg(1);
			s.previewChanges = {f.spawn, f.k, f.x, f.y};
			f.selectId(u"Q"_s, {u"P"_s, u"Q"_s});
			const auto two = e.subscriptionChanges();
			check(false, raw.arg(1).arg(2), one, 3, 4, true, true);
			f.prior = {u"P"_s};
			s.preview = uR"({"agent":{"a":{"spawn":true}},"x":3,"y":2,"p":1,"q":2})"_s;
			s.previewChanges = {f.x, f.y, q};
			const QJsonArray ids{u"P"_s, u"A"_s, u"K"_s};
			if(scenario == "ok-stale-ticket"_L1)
			{
				const auto target = f.pick(u"A"_s);
				f.checkTarget(target, {u"A"_s});
				const auto before = f.fake.requests().size();
				const auto previews = f.calls(f.previewOp), saves = f.calls(f.saveOp);
				f.send(target, ids);
				const auto stale = e.resetReview().value(u"ticket"_s).toString();
				QVERIFY(!stale.isEmpty());
				e.resolveResetReview(stale, false);
				f.send(target, ids);
				const auto live = e.resetReview();
				QVERIFY(!live.isEmpty() && live.value(u"ticket"_s).toString() != stale);
				e.resolveResetReview(stale, true);
				QCOMPARE(e.resetReview(), live);
				e.resolveResetReview(live.value(u"ticket"_s).toString(), false);
				f.checkPreviewArrival(before, previews, saves, 2);
			}
			else
				f.question(ids, scenario == "ok-confirm"_L1);
			if(scenario == "ok-confirm"_L1)
			{
				QVERIFY(!e.canRedoReset());
				const auto branch = e.subscriptionChanges();
				check(false, raw.arg(1).arg(2), one, 3, 4, true, true);
				check(true, s.preview, branch, 0, 0, true, false);
				f.receipt({f.x, f.y, q}, true);
			}
			else
			{
				QVERIFY(e.canUndoReset() && e.canRedoReset());
				check(true, raw.arg(1).arg(1), two, 0, 0, true, false);
				f.prior = {u"P"_s, u"Q"_s};
				f.receipt({f.spawn, f.k, f.x, f.y}, true);
			}
			return;
		}

		const auto draft = uR"({"x":3,"y":2})"_s;
		const auto first = uR"({"x":3,"y":1})"_s;
		const auto second = uR"({"x":3,"y":1,"z":1})"_s;
		const QJsonArray both{u"Y"_s, u"K"_s};
		f.load(uR"({"y":2})"_s, {f.h, f.k, f.y});
		e.setRawText(draft);
		const auto zero = e.subscriptionChanges();
		e.setDraftSelection(1, 2);
		s.preview = first;
		s.previewChanges = {f.x, f.k};
		f.selectId(u"Y"_s, {u"Y"_s});
		const auto one = e.subscriptionChanges();
		e.setDraftSelection(3, 4);
		s.preview = second;
		s.previewChanges = {f.x};
		f.selectId(u"K"_s, both);
		const auto two = e.subscriptionChanges();
		check(false, first, one, 3, 4, true, true);
		f.prior = {u"Y"_s};
		const auto bad = withKind(f.x, u"added"_s);
		f.checkTarget(f.pick(u"K"_s), {u"K"_s});
		f.checkTarget(f.pick(u"H"_s), {u"H"_s});
		if(scenario == "new-save"_L1 || scenario == "ok-one"_L1)
		{
			// Locked Save cannot move the stacks. receipt checks both flags before discard.
			const bool accept = scenario == "ok-one"_L1;
			f.receipt({accept ? f.x : bad, f.k}, accept);
			return;
		}
		if(scenario == "new-preview"_L1)
		{
			const auto target = f.pick(u"K"_s);
			f.checkTarget(target, {u"K"_s});
			const auto count = f.fake.requests().size();
			const auto previews = f.calls(f.previewOp), saves = f.calls(f.saveOp);
			const auto version = e.draftSerial();
			QSignalSpy replaced(&e, &Editor::draftReplaced);
			s.previewChanges = {bad};
			f.send(target, both);
			QVERIFY(!e.errorText().isEmpty() && e.resetReview().isEmpty() && !e.isBusy());
			QVERIFY(e.canEdit() && e.isDirty() && replaced.isEmpty() && e.canUndoReset() && e.canRedoReset());
			QCOMPARE(e.draftSerial(), version);
			QCOMPARE(e.rawText(), first);
			QCOMPARE(e.subscriptionChanges(), one);
			QCOMPARE(f.fake.requests().size(), count + 1);
			QCOMPARE(f.calls(f.saveOp), 0);
			f.checkPreviewArrival(count, previews, saves, 1);
			QVERIFY(replaced.isEmpty() && e.canUndoReset() && e.canRedoReset());
		}
		check(true, second, two, 0, 0, true, false);
		check(false, first, one, 3, 4, true, true);
		check(false, draft, zero, 1, 2, false, true);
		if(scenario == "ok-zero"_L1)
		{
			f.prior = {};
			f.receipt({f.x, f.k, f.y}, true);
			return;
		}
		check(true, first, one, 0, 0, true, true);
		check(true, second, two, 0, 0, true, false);
		f.prior = both;
		f.receipt({f.x}, true);
	}

	// Here new means accepted (or offered for confirmation) even after the body gates.
	void resetProjectionDelta_data()
	{
		scenarios({"new-d-scalar", "new-d-array", "new-d-null", "ok-d-parent", "ok-d-object",
		           "new-opaque-sealed", "ok-opaque-open", "ok-opaque-descendant",
		           "new-revive-whole", "new-revive-whole-save", "ok-revive-leaf", "ok-revive-leaf-save",
		           "ok-revive-empty", "ok-revive-rules", "ok-revive-put", "ok-revive-set",
		           "new-owner-set", "new-owner-set-save", "new-owner-added", "new-owner-added-save",
		           "ok-owner", "ok-owner-save", "new-owner-known", "new-owner-known-save"});
	}

	void resetProjectionDelta()
	{
		QFETCH(QString, scenario);
		BodyFixture f;
		auto& e = f.editor;
		const bool ok = scenario.startsWith(u"ok-"_s);
		const bool save = scenario.endsWith(u"-save"_s);
		const auto group = scenario.section(u'-', 1, 1);
		const bool known = scenario.startsWith(u"new-owner-known"_s);
		const auto fresh = save ? u"F"_s : QString();
		const auto z = change(u"z"_s, u"Z"_s);
		QString base, draft, result;
		QJsonArray initial, rows;
		QString target = u"Y"_s;
		QJsonArray released{u"Y"_s};

		if(group == "d"_L1)
		{
			// Only an object in the sent draft permits deleting p.n. Replacing p
			// with a scalar instead yields an anonymous Put at p, not a child op.
			base = uR"({"obj":{"p":{"n":2},"y":2}})"_s;
			initial = {pinAt({u"obj"_s, u"p"_s, u"n"_s}, u"X"_s), pinAt({u"obj"_s, u"y"_s}, u"Y"_s)};
			auto value = u"3"_s;
			if(scenario == "new-d-array"_L1) value = u"[]"_s;
			if(scenario == "new-d-null"_L1) value = u"null"_s;
			if(scenario == "ok-d-object"_L1) value = u"{}"_s;
			draft = uR"({"obj":{"p":%1,"y":2}})"_s.arg(value);
			const bool parent = scenario == "ok-d-parent"_L1;
			result = parent ? uR"({"obj":{"p":3,"y":1}})"_s : uR"({"obj":{"p":{},"y":1}})"_s;
			rows = {parent ? pinAt({u"obj"_s, u"p"_s}, {}) : hiddenChange(u"X"_s)};
		}
		else if(group == "opaque"_L1)
		{
			// Capacity controls only: a surviving agent root seals every alias
			// below it; agent.b.hidden does not seal its siblings.
			base = u"{}"_s;
			initial = {f.h, f.k};
			target = u"K"_s;
			released = {u"H"_s, u"K"_s};
			if(scenario == "ok-opaque-open"_L1)
			{
				draft = uR"({"mode":{},"provider":{},"mcp":{}})"_s;
			}
			else if(scenario == "ok-opaque-descendant"_L1)
			{
				draft = uR"({"agent":{"b":{"hidden":true}},"mode":{},"provider":{},"mcp":{}})"_s;
				rows.append(withKind(pinAt({u"agent"_s, u"b"_s, u"hidden"_s}, {}), u"added"_s));
			}
			else
			{
				draft = uR"({"agent":{},"mode":{},"provider":{},"mcp":{}})"_s;
				rows.append(withKind(change(u"agent"_s), u"added"_s));
			}
			for(const auto& key : {u"mcp"_s, u"mode"_s, u"provider"_s})
				rows.append(withKind(change(key), u"added"_s));
			result = draft;
		}
		else if(group == "revive"_L1)
		{
			// Delete x, then refresh away x upstream. A nonempty plain object
			// splits into fresh leaves. Without refresh, scalar x:1 permits set.
			const bool rules = scenario == "ok-revive-rules"_L1;
			const bool put = scenario == "ok-revive-put"_L1;
			const auto pin = rules ? change(u"tools"_s, u"U"_s) : f.x;
			auto old = f.h;
			if(rules) old = withKind(pin, u"removed"_s);
			if(put) old = withKind(pin, u"added"_s);
			base = put ? uR"({"x":2,"y":2})"_s : uR"({"y":2})"_s;
			initial = {old, f.y};
			auto field = uR"("x":{"a":3})"_s;
			if(rules) field = uR"("tools":{"t":true})"_s;
			if(scenario == "ok-revive-empty"_L1) field = uR"("x":{})"_s;
			draft = uR"({%1,"y":2})"_s.arg(field);
			result = uR"({%1,"y":1})"_s.arg(field);
			const auto row = scenario.startsWith(u"ok-revive-leaf"_s) ? pinAt({u"x"_s, u"a"_s}, fresh) : pin;
			rows = {scenario == "ok-revive-set"_L1 ? row : withKind(row, u"added"_s)};
		}
		else if(known)
		{
			base = uR"({"y":2,"z":2})"_s;
			initial = {f.h, f.y, z};
			draft = uR"({"x":4,"y":1,"z":2})"_s;
			target = u"Z"_s;
			released = {u"Y"_s, u"Z"_s};
			result = uR"({"x":4,"y":1,"z":1})"_s;
			rows = {change(u"x"_s, fresh)};
		}
		else
		{
			// X need not survive, but a surviving operation at n must keep X.
			const auto x = change(u"n"_s, u"X"_s);
			base = uR"({"n":2,"y":2})"_s;
			initial = {x, f.y};
			draft = uR"({"n":3,"y":2})"_s;
			result = uR"({"n":3,"y":1})"_s;
			const auto row = ok ? x : change(u"n"_s, fresh);
			rows = {scenario.startsWith(u"new-owner-added"_s) ? withKind(row, u"added"_s) : row};
		}

		const auto checkRows = [&](const QJsonArray& expected) {
			const auto marks = e.subscriptionChanges();
			QCOMPARE(marks.size(), expected.size());
			for(qsizetype i = 0; i < expected.size(); ++i)
			{
				const auto row = expected.at(i).toObject();
				const auto mark = marks.at(i).toMap();
				const auto path = row.value(u"path"_s).toVariant().toStringList();
				QVERIFY(mark.contains(u"path"_s));
				QCOMPARE(mark.value(u"path"_s).toStringList(), path);
				QCOMPARE(mark.value(u"kind"_s).toString(), row.value(u"kind"_s).toString());
				QCOMPARE(mark.value(u"blocked"_s), QVariant(false));
				const auto item = mark.value(u"target"_s).toMap();
				QVERIFY(item.value(u"available"_s).toBool());
				if(row.contains(u"id"_s))
					f.checkTarget(item, {row.value(u"id"_s).toString()});
				else
					f.checkTarget(item, {}, {QVariant(path)});
			}
		};
		f.load(base, initial);
		QCOMPARE(e.rawText(), base);
		checkRows(initial);
		if(known)
		{
			// Learn the hidden owner's literal path only by installing a real preview.
			const auto first = uR"({"x":3,"y":2,"z":2})"_s;
			e.setRawText(first);
			QCOMPARE(e.rawText(), first);
			QVERIFY(e.isDirty() && e.parseError().isEmpty());
			f.script.preview = uR"({"x":3,"y":1,"z":2})"_s;
			f.script.previewChanges = {f.x, z};
			f.selectId(u"Y"_s, {u"Y"_s});
			QCOMPARE(e.rawText(), f.script.preview);
			checkRows({f.x, z});
		}
		e.setRawText(draft);
		QCOMPARE(e.rawText(), draft);
		QVERIFY(e.isDirty() && e.canEdit() && e.parseError().isEmpty() && e.errorText().isEmpty());
		QVERIFY(e.resetReview().isEmpty());
		QCOMPARE(f.prior, known ? QJsonArray{u"Y"_s} : QJsonArray{});
		QCOMPARE(f.calls(f.previewOp), int(known));
		QCOMPARE(f.calls(f.saveOp), 0);
		if(save)
		{
			rows.append(known ? z : f.y);
			QString failure;
			const auto listener = connect(&e, &Editor::saveFailed, &e, [&] { failure = e.errorText(); });
			f.receipt(rows, ok);
			disconnect(listener);
			QCOMPARE(f.calls(f.previewOp), int(known));
			if(!ok) QCOMPARE(failure, u"Save outcome unknown. Keep a copy and reload before retrying."_s);
			QCOMPARE(e.rawText(), ok ? draft : base);
			checkRows(ok ? rows : initial);
			return;
		}

		f.script.preview = result;
		f.script.previewChanges = rows;
		const int extra = ok && group == "opaque"_L1 ? 1 : 0;
		f.selectId(target, released, ok, extra, extra);
		QCOMPARE(f.calls(f.previewOp), int(known) + 1 + extra);
		QVERIFY(e.resetReview().isEmpty() && e.canEdit() && e.isDirty());
		QCOMPARE(e.rawText(), ok ? result : draft);
		if(ok)
		{
			QVERIFY(e.errorText().isEmpty() && e.canUndoReset());
			checkRows(rows);
		}
		else
		{
			QCOMPARE(e.errorText(), u"Configuration is stale or unavailable. Keep a copy of your draft and reload."_s);
			f.checkTarget(f.pick(target), {target});
		}
	}

	void previewChecksReusedRemoval_data()
	{
		scenarios({"remove", "remove-model", "model", "retry", "absent", "array-index", "set", "added", "case",
		           "empty-key", "omitted", "unknown", "visible", "visible-null", "visible-gone", "alias",
		           "known", "known-null", "known-gone"});
	}

	void previewChecksReusedRemoval()
	{
		QFETCH(QString, scenario);
		EvidenceFixture f;
		auto& e = f.editor;
		QString id = u"Y"_s;
		bool accept = false;
		if(scenario.startsWith(u"known"_s))
		{
			f.reveal(scenario == "known-null"_L1 ? u"null"_s : u"3"_s);
			id = u"K"_s;
			accept = scenario == "known-gone"_L1;
			if(accept)
				e.setRawText(uR"({"y":1})"_s);
			f.script.preview = e.rawText();
			f.script.preview.insert(1, uR"("z":1,)"_s);
			f.script.previewChanges = {f.h};
		}
		else if(scenario.startsWith(u"visible"_s) || scenario == "alias"_L1)
		{
			const bool alias = scenario == "alias"_L1;
			const auto pin = alias ? pinAt({u"agent"_s, u"a"_s, u"spawn"_s}, u"X"_s) : change(u"n"_s, u"X"_s);
			f.load(alias ? uR"({"agent":{"a":{"spawn":true}},"y":2})"_s : uR"({"n":2,"y":2})"_s, {pin, f.y});
			accept = alias || scenario == "visible-gone"_L1;
			if(alias)
				e.setRawText(uR"({"agent":{"a":{"can_spawn":true}},"y":2})"_s);
			else if(accept)
				e.setRawText(uR"({"y":2})"_s);
			else if(scenario == "visible-null"_L1)
				e.setRawText(uR"({"n":null,"y":2})"_s);
			f.script.previewChanges = {hiddenChange(u"X"_s)};
		}
		else
		{
			f.load(uR"({"y":2})"_s, {f.h, f.y});
			auto row = f.x;
			if(scenario.startsWith(u"remove"_s))
				row = withKind(scenario == "remove"_L1 ? f.x : change(u"model"_s, u"H"_s), u"removed"_s);
			else if(scenario == "model"_L1 || scenario == "case"_L1)
			{
				accept = scenario == "case"_L1;
				const auto key = accept ? u"Model"_s : u"model"_s;
				row = change(key, u"H"_s);
				e.setRawText(uR"({"%1":"p/a","y":2})"_s.arg(key));
			}
			else if(scenario == "retry"_L1)
			{
				row = pinAt({u"retry"_s, u"max_delay"_s}, u"H"_s);
				e.setRawText(uR"({"retry":{"max_delay":3},"y":2})"_s);
			}
			else if(scenario == "array-index"_L1)
			{
				row = pinAt({u"x"_s, u"0"_s}, u"H"_s);
				e.setRawText(uR"({"x":[0],"y":2})"_s);
			}
			else if(scenario != "absent"_L1)
			{
				accept = true;
				if(scenario == "unknown"_L1)
					row = f.h;
				else if(scenario == "empty-key"_L1)
				{
					row = change(u""_s, u"H"_s);
					e.setRawText(uR"({"":false,"y":2})"_s);
				}
				else
				{
					e.setRawText(uR"({"x":null,"y":2})"_s);
					if(scenario == "added"_L1)
						row = withKind(row, u"added"_s);
				}
			}
			if(scenario != "omitted"_L1)
				f.script.previewChanges = {row};
		}
		if(id == "Y"_L1)
		{
			f.script.preview = e.rawText();
			f.script.preview.replace(uR"("y":2)"_s, uR"("y":1)"_s);
		}
		const auto target = f.pick(id);
		f.checkTarget(target, {id});
		auto ids = f.prior;
		ids.append(id);
		if(accept)
		{
			f.adopt(target, ids);
			return;
		}
		f.reject(target, ids, false, false);
		QCOMPARE(f.calls(u"save_config_file"_s), 0);
		// Omitting a row is not a claim about its position. Probe the preserved selection.
		f.script.previewChanges = {};
		f.adopt(target, ids);
		QSignalSpy replaced(&e, &Editor::draftReplaced);
		e.undoReset(false);
		QCOMPARE(replaced.size(), 1);
		QCOMPARE(replaced.first(), (QVariantList{1, 2}));
	}

	void saveChecksReusedRemoval_data()
	{
		scenarios({"remove", "remove-model", "retry", "absent", "present", "present-null", "new", "set", "added",
		           "scalar", "array", "rules", "equal", "parent", "child", "alias", "visible", "visible-null",
		           "visible-gone", "known", "known-null", "known-gone", "known-omit", "same", "same-move",
		           "dynamic", "repin", "prior-split", "unsplit", "legacy"});
	}

	void saveChecksReusedRemoval()
	{
		QFETCH(QString, scenario);
		EvidenceFixture f;
		auto& e = f.editor;
		if(scenario == "prior-split"_L1 || scenario == "unsplit"_L1 || scenario == "legacy"_L1)
		{
			if(scenario == "legacy"_L1)
			{
				// Get after a direct Legacy Save, not evidence that a prior Preview selected A.
				f.load(f.shell(uR"("reasoning":{"a":1,"b":2})"_s), {f.h, f.b});
				e.setRawText(f.shell(uR"("reasoning":{"a":1,"b":3})"_s));
				f.receipt({f.h, f.b}, true);
				return;
			}
			f.load(f.shell(uR"("reasoning":{"a":2,"b":2})"_s), {f.h, f.a, f.b});
			if(scenario == "prior-split"_L1)
				f.releaseA();
			e.setRawText(f.shell(uR"("thinking":false)"_s));
			const auto whole = pinAt(f.model + QStringList{u"thinking"_s}, u"H"_s);
			f.receipt({withKind(whole, u"added"_s)}, scenario == "unsplit"_L1);
			return;
		}
		if(scenario.startsWith(u"known"_s) || scenario.startsWith(u"same"_s) || scenario == "repin"_L1)
		{
			f.reveal(scenario == "known-null"_L1 ? u"null"_s : u"3"_s);
			if(scenario.startsWith(u"same"_s))
			{
				e.discard();
				f.prior = {};
				auto rows = f.script.changes;
				if(scenario == "same-move"_L1)
					rows[0] = change(u"other"_s, u"H"_s);
				f.receipt(rows, scenario == "same"_L1, true);
			}
			else if(scenario == "repin"_L1)
			{
				e.setRawText(uR"({"x":3,"y":7})"_s);
				f.receipt({f.x, f.k, change(u"y"_s, u"new"_s)}, true);
			}
			else if(scenario == "known-omit"_L1)
			{
				e.setRawText(uR"({"x":1,"y":1})"_s);
				f.receipt({f.k}, true);
			}
			else
			{
				const bool gone = scenario == "known-gone"_L1;
				if(gone)
					e.setRawText(uR"({"y":1})"_s);
				f.receipt({f.h, f.k}, gone);
			}
			return;
		}
		if(scenario.startsWith(u"visible"_s))
		{
			f.load(uR"({"n":2,"k":1})"_s, {change(u"n"_s, u"X"_s)});
			const bool gone = scenario == "visible-gone"_L1;
			e.setRawText(gone ? uR"({"k":3})"_s : scenario == "visible"_L1 ? uR"({"n":2,"k":3})"_s : uR"({"n":null,"k":3})"_s);
			f.receipt({hiddenChange(u"X"_s), change(u"k"_s, u"K"_s)}, gone);
			return;
		}
		if(scenario == "new"_L1 || scenario.startsWith(u"present"_s))
		{
			f.load(scenario == "present-null"_L1 ? uR"({"x":null})"_s : uR"({"x":1})"_s, {f.h});
			e.setRawText(uR"({"x":2})"_s);
			if(scenario == "new"_L1)
				f.receipt({f.h, change(u"x"_s, u"new"_s)}, true);
			else
				f.receipt({f.x}, false);
			return;
		}
		if(scenario == "equal"_L1 || scenario == "child"_L1 || scenario == "parent"_L1)
		{
			// An omitted original Remove still occupies its literal slot.
			const QStringList leaf{u"x"_s, u"c"_s};
			const auto other = scenario == "parent"_L1 ? pinAt(leaf, u"O"_s) : change(u"x"_s, u"O"_s);
			f.load(u"{}"_s, {f.h, withKind(other, u"removed"_s)});
			e.setRawText(uR"({"x":{"c":1}})"_s);
			f.receipt({scenario == "child"_L1 ? pinAt(leaf, u"H"_s) : f.x}, false);
			return;
		}
		if(scenario == "alias"_L1)
		{
			f.load(uR"({"agent":{"a":{"spawn":true}}})"_s, {f.h});
			e.setRawText(uR"({"agent":{"a":{"can_spawn":false}}})"_s);
			f.receipt({pinAt({u"agent"_s, u"a"_s, u"can_spawn"_s}, u"H"_s)}, false);
			return;
		}
		if(scenario == "array"_L1 || scenario == "scalar"_L1 || scenario == "rules"_L1)
		{
			const auto key = scenario == "rules"_L1 ? u"tools"_s : u"x"_s;
			const auto before = scenario == "array"_L1 ? u"[]"_s : scenario == "scalar"_L1 ? u"0"_s : u"{}"_s;
			f.load(uR"({"%1":%2})"_s.arg(key, before), {f.h});
			e.setRawText(uR"({"%1":{"c":1}})"_s.arg(key));
			f.receipt({pinAt({key, u"c"_s}, u"H"_s)}, false);
			return;
		}
		f.load(uR"({"y":2})"_s, {f.h});
		e.setRawText(uR"({"y":1})"_s);
		auto row = f.x;
		const bool accept = scenario == "set"_L1 || scenario == "added"_L1 || scenario == "dynamic"_L1;
		if(accept)
		{
			e.setRawText(uR"({"y":1,"x":3})"_s);
			if(scenario == "added"_L1)
				row = withKind(row, u"added"_s);
			if(scenario == "dynamic"_L1)
				f.stub.m_activeSubscription->insert(u"last_checked_at"_s, 123);
		}
		else if(scenario == "retry"_L1)
		{
			e.setRawText(uR"({"y":1,"retry":{"max_delay":3}})"_s);
			row = pinAt({u"retry"_s, u"max_delay"_s}, u"H"_s);
		}
		else if(scenario != "absent"_L1)
			row = withKind(scenario == "remove"_L1 ? f.x : change(u"model"_s, u"H"_s), u"removed"_s);
		f.receipt({row, f.y}, accept);
	}

	// U removing a present retry is not a fresh Put missing its leaf. Keep this
	// independent of literal/literal-negative (Y released, only F set on Save).
	// The former positive probe's receipt, independently: old clients accept it.
	void resurrectedRetryCannotStillBeRemoved()
	{
		EvidenceFixture f;
		const auto removed = withKind(change(u"retry"_s, u"U"_s), u"removed"_s);
		f.load(uR"({"y":2})"_s, {removed, f.y});
		f.editor.setRawText(uR"({"y":2,"retry":{"max_delay":1}})"_s);
		f.script.preview = uR"({"y":1,"retry":{"max_delay":1}})"_s;
		const auto target = f.pick(u"Y"_s);
		f.checkTarget(target, {u"Y"_s});
		f.adopt(target, {u"Y"_s});
		f.editor.setRawText(u"{\"y\":1,\"retry\":{\"max_delay\":2}}\n"_s);
		f.receipt({removed}, false);
	}

	void retainedAncestorBlocksReset_data()
	{
		scenarios({"draft", "mode", "other-parent", "near", "saved", "extra-parent", "parent", "both",
		           "literal", "literal-negative", "literal-released"});
	}

	void retainedAncestorBlocksReset()
	{
		QFETCH(QString, scenario);
		EvidenceFixture f;
		auto& e = f.editor;
		if(scenario.startsWith(u"literal"_s))
		{
			const auto u = withKind(change(u"retry"_s, u"U"_s), u"removed"_s);
			f.load(uR"({"y":2})"_s, {u, f.y});
			const bool released = scenario == "literal-released"_L1;
			if(!released)
				e.setRawText(uR"({"y":2,"retry":{"max_delay":1}})"_s);
			const auto y = released ? u"2"_s : u"1"_s;
			f.script.preview = uR"({"y":%1,"retry":{"max_delay":1}})"_s.arg(y);
			const auto id = released ? u"U"_s : u"Y"_s;
			if(released)
				f.script.previewChanges = {f.y};
			f.adopt(f.pick(id), {id});
			e.setRawText(uR"({"y":%1,"retry":{"max_delay":2}})"_s.arg(y));
			const QStringList path{u"retry"_s, u"max_delay"_s};
			const auto target = f.exact(path);
			f.checkTarget(target, {}, {QVariant(path)});
			f.stub.m_rejectPreview = scenario == "literal-negative"_L1;
			if(released)
				f.adopt(target, {id});
			else
			{
				// Resurrecting the object diffs its leaves; U cannot still delete retry.
				f.script.savedChanges = QJsonArray{pinAt(path, u"F"_s)};
				f.reject(target, {id});
			}
			return;
		}
		const auto root = scenario == "mode"_L1 ? scenario : u"agent"_s;
		const auto parent = scenario == "other-parent"_L1 ? u"b"_s : u"a"_s;
		const auto key = scenario == "near"_L1 ? u"can_spawn2"_s : u"can_spawn"_s;
		const QStringList child{root, parent, key, u"k"_s};
		const auto a = withKind(pinAt(child, u"A"_s), u"added"_s);
		const bool draft = scenario == "draft"_L1 || scenario == "mode"_L1 || parent == "b"_L1 || key != "can_spawn"_L1;
		const auto text = uR"({"%1":{"a":{%2}%3},"y":%4})"_s;
		const auto other = parent == "b"_L1 ? uR"(,"b":{})"_s : QString();
		const auto leaf = uR"("%1":{"k":2})"_s.arg(key);
		const auto base = text.arg(root, draft ? QString() : leaf, other, u"2"_s);
		f.load(base, draft ? QJsonArray{f.h, f.k, f.y} : QJsonArray{a, f.h, f.y});
		e.setRawText(text.arg(root, uR"("spawn":false)"_s, other, u"2"_s));
		f.script.preview = text.arg(root, uR"("spawn":false)"_s, other, u"1"_s);
		f.script.previewChanges = {pinAt({root, u"a"_s, u"spawn"_s}, u"H"_s)};
		if(draft)
			f.script.previewChanges.append(f.k);
		f.adopt(f.pick(u"Y"_s), {u"Y"_s});
		e.discard();
		f.prior = {};
		if(draft)
		{
			auto edited = base;
			edited.replace(uR"("%1":{})"_s.arg(parent), uR"("%1":{%2})"_s.arg(parent, leaf));
			e.setRawText(edited);
			const auto target = f.exact(child);
			f.checkTarget(target, {}, {QVariant(child)});
			f.script.preview = base;
			f.script.previewChanges = {f.h, f.k, f.y};
			if(parent == "b"_L1 || key != "can_spawn"_L1)
			{
				f.adopt(target, {});
				return;
			}
			f.script.preview = text.arg(root, uR"("permission":{"*":"ask"})"_s, other, u"2"_s);
			f.script.previewChanges = {f.h, f.y};
			f.reject(target, {u"K"_s});
			return;
		}
		const bool saved = scenario == "saved"_L1;
		const bool pickA = saved || scenario == "extra-parent"_L1;
		const auto id = pickA ? u"A"_s : u"H"_s;
		auto target = f.pick(id);
		f.checkTarget(target, {id});
		f.script.preview = text.arg(root, saved ? QString() : uR"("spawn":true)"_s, other, u"2"_s);
		f.script.previewChanges = saved ? QJsonArray{f.h, f.y} : QJsonArray{f.y};
		QJsonArray ids{u"A"_s};
		if(!saved)
			ids.append(u"H"_s);
		if(pickA)
		{
			f.reject(target, ids);
			return;
		}
		if(scenario == "both"_L1)
			target.insert(u"ids"_s, QStringList{u"H"_s, u"A"_s});
		f.adopt(target, ids, scenario == "parent"_L1 ? 1 : 0);
		e.undoReset(false);
		QCOMPARE(e.rawText(), base);
		e.undoReset(true);
		f.saveDraft();
	}

	void reverseAliasAcrossRounds_data()
	{
		scenarios({"after-a", "after-a-no-x", "only-h", "first", "unrelated", "redo", "sibling", "suffix", "two-suffixes",
		           "new-evidence", "equal-group"});
	}

	void reverseAliasAcrossRounds()
	{
		QFETCH(QString, scenario);
		EvidenceFixture f;
		auto& e = f.editor;
		if(scenario == "new-evidence"_L1 || scenario == "equal-group"_L1)
		{
			const bool equal = scenario == "equal-group"_L1;
			const auto base = equal ? uR"("reasoning":2)"_s : uR"("reasoning":{"a":2,"b":2})"_s;
			f.load(f.shell(base, uR"(,"y":2)"_s), {f.h, equal ? pinAt(f.root, u"A"_s) : f.a, f.y});
			f.script.preview = f.shell(equal ? uR"("reasoning":1)"_s : uR"("reasoning":{"a":1,"b":2})"_s, uR"(,"y":2)"_s);
			f.script.previewChanges = {f.h, f.y};
			f.adopt(f.pick(u"A"_s), {u"A"_s});
			e.setRawText(f.shell(uR"("thinking":false)"_s, uR"(,"y":2)"_s));
			f.script.preview = f.shell(uR"("thinking":false)"_s, uR"(,"y":1)"_s);
			f.script.previewChanges = {pinAt(f.model + QStringList{u"thinking"_s}, u"H"_s)};
			f.reject(f.pick(u"Y"_s), {u"A"_s, u"Y"_s});
			return;
		}
		if(scenario.endsWith(u"suffix"_s) || scenario == "two-suffixes"_L1)
		{
			// No saved writer. A shorter reverse slot may be closed but thinking.b remains possible.
			const bool two = scenario == "two-suffixes"_L1;
			QJsonArray marks{f.h, hiddenChange(u"A"_s), hiddenChange(u"B"_s), f.y};
			if(two)
				marks.append(hiddenChange(u"C"_s));
			f.load(uR"({"y":2})"_s, marks);
			const auto fields = uR"("reasoning":{"a":2,"b":2,"c":2})"_s;
			e.setRawText(f.shell(fields, uR"(,"y":2)"_s));
			f.script.preview = f.shell(fields, uR"(,"y":1)"_s);
			const auto c = pinAt(f.root + QStringList{u"c"_s}, u"C"_s);
			f.script.previewChanges = {f.h, f.a, f.b};
			if(two)
				f.script.previewChanges.append(c);
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
			f.script.previewChanges.removeAt(1);
			f.adopt(f.pick(u"A"_s), {u"Y"_s, u"A"_s});
			f.script.previewChanges = {};
			if(two)
			{
				f.script.savedChanges = QJsonArray{f.h, f.b, c};
				f.reject(f.pick(u"H"_s), {u"Y"_s, u"A"_s, u"H"_s, u"B"_s, u"C"_s});
			}
			else
				f.adopt(f.pick(u"H"_s), {u"Y"_s, u"A"_s, u"H"_s, u"B"_s}, 1);
			return;
		}
		const bool unrelated = scenario == "unrelated"_L1;
		const bool sibling = scenario == "sibling"_L1;
		const auto fields = uR"("reasoning":{"a":2,"b":2})"_s;
		QJsonArray marks{f.h, f.a, f.b};
		if(unrelated)
			marks.append(f.y);
		if(sibling)
			marks.append(f.k);
		f.load(f.shell(fields, unrelated ? uR"(,"y":2)"_s : QString()), marks);
		const bool first = unrelated || sibling || scenario == "first"_L1;
		if(unrelated)
		{
			f.script.preview = f.shell(fields, uR"(,"y":1)"_s);
			f.script.previewChanges = {f.h, f.a, f.b};
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
		}
		else if(!first)
			f.releaseA();
		f.script.previewChanges = {};
		f.script.preview = f.shell(sibling ? uR"("reasoning":{"a":1,"b":1,"k":1})"_s : uR"("reasoning":{"a":1,"b":1})"_s,
		                           unrelated ? uR"(,"y":1)"_s : QString());
		const QJsonArray all{u"H"_s, u"A"_s, u"B"_s};
		f.checkTarget(f.pick(u"H"_s), {u"H"_s});
		if(first)
		{
			auto ids = all;
			if(unrelated)
				ids.prepend(u"Y"_s);
			if(sibling)
				ids.append(u"K"_s);
			f.adopt(f.pick(u"H"_s), ids, sibling ? 3 : 2, int(sibling));
			e.undoReset(false);
			e.undoReset(true);
			f.saveDraft();
			return;
		}
		if(scenario == "redo"_L1)
		{
			e.undoReset(false);
			f.prior = {};
			f.send(f.pick(u"H"_s), all);
			const auto review = e.resetReview();
			QCOMPARE(review.value(u"count"_s).toInt(), 2);
			e.resolveResetReview(review.value(u"ticket"_s).toString(), false);
			QVERIFY(e.canRedoReset());
			e.undoReset(true);
			f.prior = {u"A"_s};
		}
		if(scenario == "only-h"_L1)
		{
			f.script.preview = f.shell(uR"("reasoning":{"a":1,"b":2})"_s, uR"(,"x":1)"_s);
			f.script.previewChanges = {f.b};
			f.adopt(f.pick(u"H"_s), {u"A"_s, u"H"_s});
			f.saveDraft();
			return;
		}
		if(scenario != "after-a-no-x"_L1)
			f.script.preview.insert(1, uR"("x":1,)"_s);
		f.reject(f.pick(u"H"_s), {u"A"_s, u"H"_s, u"B"_s});
	}

	void resetEvidenceLifetime_data()
	{
		scenarios({"reopen", "reset", "late", "ticket", "conflict", "fork", "trim", "rehide"});
	}

	void resetEvidenceLifetime()
	{
		QFETCH(QString, scenario);
		EvidenceFixture f;
		auto& e = f.editor;
		if(scenario == "conflict"_L1)
		{
			f.script.status = u"conflict"_s;
			auto blocked = f.y;
			blocked.insert(u"blocked"_s, true);
			f.load(uR"({"y":2,"x":3,"old":1})"_s, {blocked, f.x});
			f.script.preview = uR"({"y":1,"x":3,"new":1})"_s;
			f.script.previewChanges = {f.x};
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
			f.script.previewChanges = {};
			f.script.preview = uR"({"y":1,"x":1,"new":2})"_s;
			f.reject(f.pick(u"H"_s), {u"Y"_s, u"H"_s}, false, false);
			e.undoReset(false);
			f.prior = {};
			QCOMPARE(e.editStatus(), u"conflict"_s);
			f.script.preview = uR"({"y":1,"x":3,"other":2})"_s;
			f.script.previewChanges = {f.x};
			f.adopt(f.pick(u"Y"_s), {u"Y"_s});
			return;
		}
		if(scenario == "late"_L1 || scenario == "ticket"_L1)
		{
			const auto pin = pinAt({u"agent"_s, u"a"_s, u"can_spawn"_s}, u"A"_s);
			f.load(uR"({"agent":{"a":{"can_spawn":true}}})"_s, {pin, f.h, f.k});
			e.setRawText(uR"({"agent":{"a":{"can_spawn":true}},"x":3})"_s);
			f.script.preview = uR"({"agent":{"a":{"spawn":true}},"x":3})"_s;
			f.script.previewChanges = {f.x};
			const bool late = scenario == "late"_L1;
			const auto original = f.fake.onRequest;
			QList<QJsonObject> held;
			QString ticket;
			if(late)
			{
				f.fake.onRequest = [&](const auto& r) {
					if(r.value(u"op"_s).toString() == "preview_config_reset"_L1)
						held.append(r);
					else
						original(r);
				};
				e.resetOverrides(f.pick(u"A"_s), false);
				QTRY_COMPARE(held.size(), 1);
			}
			else
			{
				f.send(f.pick(u"A"_s), {u"A"_s, u"K"_s});
				ticket = e.resetReview().value(u"ticket"_s).toString();
				QVERIFY(!ticket.isEmpty());
			}
			e.reset();
			e.open();
			QTRY_VERIFY(e.canEdit() && !e.isBusy());
			if(late)
			{
				e.resetOverrides(f.pick(u"A"_s), false);
				QTRY_COMPARE(held.size(), 2);
				f.fake.onRequest = original;
				f.script.previewRelease = QJsonArray{u"A"_s, u"K"_s};
				original(held.first());
				f.barrier();
				QVERIFY(e.isLoading() && e.resetReview().isEmpty() && !e.isDirty());
			}
			f.script.preview = uR"({"agent":{"a":{"spawn":true}}})"_s;
			f.script.previewChanges = {f.k};
			if(late)
			{
				f.script.previewRelease = QJsonArray{u"A"_s, u"H"_s};
				original(held.last());
				QTRY_VERIFY(!e.isLoading());
			}
			else
				f.send(f.pick(u"A"_s), {u"A"_s, u"H"_s});
			const auto next = e.resetReview().value(u"ticket"_s).toString();
			QVERIFY(!next.isEmpty() && next != ticket);
			e.resolveResetReview(ticket, true);
			QVERIFY(e.isBusy() && !e.isDirty());
			e.resolveResetReview(next, true);
			QCOMPARE(e.rawText(), f.script.preview);
			return;
		}
		f.reveal(u"3"_s);
		const bool reload = scenario == "reopen"_L1 || scenario == "reset"_L1;
		if(reload)
		{
			e.discard();
			if(scenario == "reset"_L1)
				e.reset();
			e.open();
			QTRY_VERIFY(e.canEdit() && !e.isBusy());
			QVERIFY(e.setMode(u"json"_s));
			f.prior = {};
		}
		else if(scenario == "fork"_L1)
		{
			e.undoReset(false);
			f.prior = {};
		}
		else
		{
			for(int i = 0; i < (scenario == "trim"_L1 ? 13 : 1); ++i)
			{
				e.setRawText(uR"({"y":1,"t":3})"_s);
				f.script.preview = uR"({"y":1})"_s;
				f.script.previewChanges = {f.h, f.k};
				f.adopt(f.exact({u"t"_s}), {u"Y"_s});
			}
		}
		const auto y = f.prior.isEmpty() ? u"2"_s : u"1"_s;
		e.setRawText(uR"({"other":3,"y":%1})"_s.arg(y));
		f.script.preview = uR"({"other":3,"y":%1,"z":1})"_s.arg(y);
		f.script.previewChanges = {change(u"other"_s, u"H"_s)};
		if(f.prior.isEmpty())
			f.script.previewChanges.append(f.y);
		auto ids = f.prior;
		ids.append(u"K"_s);
		if(reload)
			f.adopt(f.pick(u"K"_s), ids);
		else
			f.reject(f.pick(u"K"_s), ids);
	}

	void resetReentryCannotRestoreDiscardedDraft_data()
	{
		QTest::addColumn<QString>("phase");
		QTest::addColumn<bool>("reset");
		for(const char* name : {"direct", "review", "undo", "redo", "early"})
		{
			QTest::addRow("%s-discard", name) << QString::fromLatin1(name) << false;
			QTest::addRow("%s-reset", name) << QString::fromLatin1(name) << true;
		}
	}

	void resetReentryCannotRestoreDiscardedDraft()
	{
		QFETCH(QString, phase);
		QFETCH(bool, reset);
		ResetFixture f;
		const bool review = phase == "review"_L1;
		QJsonArray pins{pinAt({u"agent"_s, u"a"_s, u"can_spawn"_s}, u"A"_s)};
		QJsonArray release{u"A"_s};
		if(review)
		{
			pins.append(hiddenChange(u"H"_s));
			release.append(u"H"_s);
		}
		f.load(uR"({"agent":{"a":{"can_spawn":true}},"x":1})"_s, pins);
		f.editor.setRawText(uR"({"agent":{"a":{"can_spawn":true}},"x":9})"_s);
		f.script.preview = uR"({"agent":{"a":{"can_spawn":false}},"x":9})"_s;
		f.script.previewChanges = {change(u"x"_s)};
		const bool history = phase == "undo"_L1 || phase == "redo"_L1;
		if(history)
		{
			f.adopt(f.pick(u"A"_s), release);
			if(phase == "redo"_L1)
			{
				f.editor.undoReset(false);
			}
		}
		int calls = 0;
		const auto interrupt = [&] {
			++calls;
			if(reset)
			{
				f.editor.reset();
			}
			else
			{
				f.editor.discard();
			}
		};
		QSignalSpy replaced(&f.editor, &workspace::ConfigEditorController::draftReplaced);
		if(phase == "early"_L1)
		{
			connect(&f.editor, &workspace::ConfigEditorController::draftEditsChanged, &f.editor, interrupt, Qt::SingleShotConnection);
		}
		else
		{
			connect(&f.editor, &workspace::ConfigEditorController::draftReplaced, &f.editor, interrupt, Qt::SingleShotConnection);
		}
		if(history)
		{
			f.editor.undoReset(phase == "redo"_L1);
		}
		else
		{
			f.send(f.pick(u"A"_s), release);
			if(review)
			{
				const auto ticket = f.editor.resetReview().value(u"ticket"_s).toString();
				QVERIFY(!ticket.isEmpty());
				f.editor.resolveResetReview(ticket, true);
			}
		}
		QCOMPARE(calls, 1);
		QCOMPARE(replaced.size(), (phase == "early"_L1 ? 0 : 1) + (reset ? 0 : 1));
		QVERIFY(!f.editor.isBusy() && !f.editor.canUndoReset() && !f.editor.canRedoReset());
		QVERIFY(!f.editor.isDirty() && f.editor.resetReview().isEmpty());
		f.editor.undoReset(false);
		f.editor.undoReset(true);
		QCOMPARE(f.editor.rawText(), reset ? u"{}\n"_s : f.stub.m_activeRaw);
	}

	void openLoadsProfilesAndPreservesUnknownKeysAndInterpolations()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());

		f.editor.open(u"/work"_s);
		QTRY_VERIFY(!f.editor.isLoading());
		QCOMPARE(f.editor.selectedFile(), u"ref.json"_s);
		QVERIFY(f.editor.isSelectedFileActive());
		QVERIFY(f.editor.selectedFileExists());
		QCOMPARE(f.editor.files().size(), 2);
		QVERIFY(f.editor.hasJsoncOverride());
		QCOMPARE(f.editor.projectOverrides(), (QStringList{u"/work/.ref/ref.json"_s}));
		QCOMPARE(f.editor.envStatus().value(u"ANTHROPIC_API_KEY"_s).toBool(), true);
		QCOMPARE(f.editor.mode(), u"visual"_s);
		QVERIFY(!f.editor.isDirty());

		// Visual mutation keeps sibling/unknown keys and {env:...} intact.
		f.editor.setValueAt({u"compaction"_s, u"auto"_s}, false);
		QVERIFY(f.editor.isDirty());
		QCOMPARE(f.editor.valueAt({u"provider"_s, u"anthropic"_s, u"options"_s, u"apiKey"_s}).toString(),
		         u"{env:ANTHROPIC_API_KEY}"_s);
		QCOMPARE(f.editor.valueAt({u"provider"_s, u"anthropic"_s, u"options"_s, u"extraBody"_s, u"custom"_s}).toInt(), 42);
		QCOMPARE(f.editor.valueAt({u"unknownFutureKey"_s, u"keep"_s}).toBool(), true);
		QCOMPARE(f.editor.boolAt({u"unknownFutureKey"_s, u"keep"_s}, false), true);
		QCOMPARE(f.editor.boolAt({u"compaction"_s, u"auto"_s}, true), false);
		QCOMPARE(f.editor.boolAt({u"model"_s}, false), false);
		QCOMPARE(f.editor.boolAt({u"model"_s}, true), true);
		QCOMPARE(f.editor.boolAt({u"provider"_s, u"anthropic"_s, u"options"_s, u"extraBody"_s, u"custom"_s}, true), true);

		// Discard restores clean baseline.
		f.editor.discard();
		QVERIFY(!f.editor.isDirty());
		QVERIFY(!f.editor.contains({u"compaction"_s, u"auto"_s}));
		QCOMPARE(f.editor.boolAt({u"compaction"_s, u"auto"_s}, true), true);
		QCOMPARE(f.editor.boolAt({u"compaction"_s, u"auto"_s}, false), false);
	}

	void modeSwitchingValidatesJsoncAndBlocksBrokenSyntax()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open();
		QTRY_VERIFY(!f.editor.isLoading());

		// Unmodified visual -> json keeps raw comments intact.
		QVERIFY(f.editor.setMode(u"json"_s));
		QVERIFY(f.editor.rawText().contains(u"// user comment"_s));

		// Broken JSON blocks switching back to visual and populates parseError.
		f.editor.setRawText(u"{ broken_json: "_s);
		QVERIFY(f.editor.isDirty());
		QVERIFY(!f.editor.parseError().isEmpty());
		QVERIFY(!f.editor.setMode(u"visual"_s));
		QCOMPARE(f.editor.mode(), u"json"_s);

		// Valid JSONC with comments & trailing comma switches cleanly to visual.
		f.editor.setRawText(u"{\n  // ok\n  \"model\": \"openai/gpt-5\",\n}\n"_s);
		QVERIFY(f.editor.parseError().isEmpty());
		QVERIFY(f.editor.setMode(u"visual"_s));
		QCOMPARE(f.editor.mode(), u"visual"_s);
		QCOMPARE(f.editor.valueAt({u"model"_s}).toString(), u"openai/gpt-5"_s);
	}

	void saveCreateSelectAndDeleteProfiles()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open(u"/work"_s);
		QTRY_VERIFY(!f.editor.isLoading());

		QSignalSpy savedSpy(&f.editor, &workspace::ConfigEditorController::saved);
		QSignalSpy toastSpy(&f.editor, &workspace::ConfigEditorController::toastRequested);
		f.editor.setStringAt({u"default_agent"_s}, u"plan"_s);
		QVERIFY(f.editor.isDirty());

		f.editor.save();
		QTRY_COMPARE(savedSpy.count(), 1);
		QVERIFY(!f.editor.isDirty());
		QVERIFY(f.stub.m_activeRaw.contains(u"\"default_agent\": \"plan\""_s));
		QCOMPARE(toastSpy.last().at(1).toString(), u"Saved ref.json — click Reload to apply"_s);

		// Load backup without activating and save a backup edit.
		f.editor.loadFile(u"ref.json.1.bak"_s);
		QTRY_COMPARE(f.editor.selectedFile(), u"ref.json.1.bak"_s);
		QVERIFY(!f.editor.isSelectedFileActive());
		QCOMPARE(f.editor.valueAt({u"model"_s}).toString(), u"openai/gpt-5"_s);
		f.editor.setStringAt({u"default_agent"_s}, u"build"_s);
		f.editor.save();
		QTRY_COMPARE(savedSpy.count(), 2);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Saved backup profile ref.json.1.bak"_s);

		// Activate backup -> swaps into ref.json without triggering reload_config.
		toastSpy.clear();
		f.editor.activateProfile(u"ref.json.1.bak"_s);
		QTRY_COMPARE(f.editor.selectedFile(), u"ref.json"_s);
		QVERIFY(f.editor.isSelectedFileActive());
		QCOMPARE(f.editor.valueAt({u"model"_s}).toString(), u"openai/gpt-5"_s);
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Activated configuration profile — click Reload to apply"_s);

		// Create new profile when ref.json exists -> creates a .bak profile without overwriting ref.json.
		const QString activeBeforeCreate = f.stub.m_activeRaw;
		toastSpy.clear();
		f.editor.createProfile(u"Fresh Clone"_s, true);
		QTRY_COMPARE(f.editor.selectedFile(), u"ref.json.1.bak"_s);
		QVERIFY(!f.editor.isSelectedFileActive());
		QCOMPARE(f.editor.valueAt({u"$name"_s}).toString(), u"Fresh Clone"_s);
		QCOMPARE(f.editor.valueAt({u"model"_s}).toString(), u"openai/gpt-5"_s);
		QCOMPARE(f.stub.m_activeRaw, activeBeforeCreate);
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Created backup profile ref.json.1.bak"_s);

		// Delete backup profile.
		toastSpy.clear();
		f.editor.deleteProfile(u"ref.json.1.bak"_s);
		QTRY_COMPARE(f.editor.files().size(), 1);
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Deleted ref.json.1.bak"_s);

		// Delete active ref.json when no backup remains, then create a new profile -> creates ref.json directly.
		toastSpy.clear();
		f.editor.deleteProfile(u"ref.json"_s);
		QTRY_VERIFY(!f.editor.selectedFileExists());
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Deleted ref.json — click Reload to apply"_s);

		toastSpy.clear();
		f.editor.createProfile(u"Bootstrap"_s, false);
		QTRY_VERIFY(f.editor.selectedFileExists());
		QCOMPARE(f.editor.selectedFile(), u"ref.json"_s);
		QVERIFY(f.editor.isSelectedFileActive());
		QCOMPARE(f.editor.valueAt({u"$name"_s}).toString(), u"Bootstrap"_s);
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Created ref.json — click Reload to apply"_s);

		// None of save/create/activate/delete auto-reload live runtime configuration.
		for(const QJsonObject& req : std::as_const(f.stub.m_requests))
		{
			QVERIFY(req.value(u"op"_s).toString() != u"reload_config"_s);
		}
	}

	void brokenDiskFileOpensDirectlyInJsonMode()
	{
		EditorFixture f;
		f.stub.m_activeRaw = u"{ invalid "_s;
		QTRY_VERIFY(f.connection.isConnected());

		f.editor.open();
		QTRY_VERIFY(!f.editor.isLoading());
		QCOMPARE(f.editor.mode(), u"json"_s);
		QVERIFY(!f.editor.parseError().isEmpty());
	}

	void providerPresetsAndSerializedJsonHelpersWork()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open();
		QTRY_VERIFY(!f.editor.isLoading());

		const QString createdKey = f.editor.addProviderPreset(u"ollama"_s);
		QCOMPARE(createdKey, u"ollama"_s);
		QCOMPARE(f.editor.valueAt({u"provider"_s, u"ollama"_s, u"options"_s, u"baseURL"_s}).toString(),
		         u"http://localhost:11434/v1"_s);

		QVERIFY(f.editor.renameKeyAt({u"provider"_s}, u"ollama"_s, u"local-vllm"_s));
		QVERIFY(f.editor.contains({u"provider"_s, u"local-vllm"_s}));

		const QString err = f.editor.setSerializedJsonAt({u"permission"_s}, u"{\"bash\": {\"*\": \"ask\"}}"_s);
		QVERIFY(err.isEmpty());
		QCOMPARE(f.editor.valueAt({u"permission"_s, u"bash"_s, u"*"_s}).toString(), u"ask"_s);
	}

	void preservesKeyOrderOrderedEntriesAndOrderedPermissions()
	{
		EditorFixture f;
		f.stub.m_activeRaw = u"{\n"
		                     "  \"zebra\": true,\n"
		                     "  \"permission\": {\n"
		                     "    \"edit\": {\n"
		                     "      \"*.lock\": \"deny\",\n"
		                     "      \"src/**\": \"allow\",\n"
		                     "      \"*\": \"ask\"\n"
		                     "    },\n"
		                     "    \"bash\": \"ask\"\n"
		                     "  },\n"
		                     "  \"provider\": {\n"
		                     "    \"openai\": {\n"
		                     "      \"options\": {\n"
		                     "        \"extraBody\": {\n"
		                     "          \"numeric_text\": \"123\",\n"
		                     "          \"count\": 123,\n"
		                     "          \"tier\": \"flex\"\n"
		                     "        }\n"
		                     "      }\n"
		                     "    }\n"
		                     "  },\n"
		                     "  \"alpha\": 1\n"
		                     "}\n"_s;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open(u"/work"_s);
		QTRY_VERIFY(!f.editor.isLoading());

		// Baseline key order comes from rawText even though QJsonObject sorted `parsed` alphabetically.
		QCOMPARE(f.editor.keysAt({}), (QStringList{u"zebra"_s, u"permission"_s, u"provider"_s, u"alpha"_s}));
		QVERIFY(!f.editor.isDirty());

		const QStringList extraBodyPath{u"provider"_s, u"openai"_s, u"options"_s, u"extraBody"_s};
		const QVariantList entries = f.editor.orderedEntriesAt(extraBodyPath);
		QCOMPARE(entries.size(), 3);
		QCOMPARE(entries.at(0).toMap().value(u"key"_s).toString(), u"numeric_text"_s);
		QCOMPARE(entries.at(0).toMap().value(u"json"_s).toString(), u"\"123\""_s);
		QCOMPARE(entries.at(1).toMap().value(u"key"_s).toString(), u"count"_s);
		QCOMPARE(entries.at(1).toMap().value(u"json"_s).toString(), u"123"_s);
		QCOMPARE(entries.at(2).toMap().value(u"key"_s).toString(), u"tier"_s);
		QCOMPARE(entries.at(2).toMap().value(u"json"_s).toString(), u"\"flex\""_s);

		// Writing back identical ordered entries is a no-op; reordering keys marks dirty and keeps types.
		f.editor.setOrderedObjectAt(extraBodyPath, entries, true, false);
		QVERIFY(!f.editor.isDirty());
		const QVariantList reorderedEntries{entries.at(2), entries.at(0), entries.at(1)};
		f.editor.setOrderedObjectAt(extraBodyPath, reorderedEntries, true, false);
		QVERIFY(f.editor.isDirty());
		QCOMPARE(f.editor.keysAt(extraBodyPath), (QStringList{u"tier"_s, u"numeric_text"_s, u"count"_s}));
		QCOMPARE(f.editor.valueAt({u"provider"_s, u"openai"_s, u"options"_s, u"extraBody"_s, u"numeric_text"_s}).metaType().id(),
		         QMetaType::QString);
		QCOMPARE(f.editor.valueAt({u"provider"_s, u"openai"_s, u"options"_s, u"extraBody"_s, u"count"_s}).toInt(), 123);
		f.editor.discard();
		QVERIFY(!f.editor.isDirty());
		QCOMPARE(f.editor.keysAt(extraBodyPath), (QStringList{u"numeric_text"_s, u"count"_s, u"tier"_s}));

		// Ordered permission rules preserve both outer tool order and inner multi-pattern order.
		const QVariantList rules = f.editor.permissionAt({u"permission"_s}).toList();
		QCOMPARE(rules.size(), 4);
		QCOMPARE(rules.at(0).toMap().value(u"tool"_s).toString(), u"edit"_s);
		QCOMPARE(rules.at(0).toMap().value(u"pattern"_s).toString(), u"*.lock"_s);
		QCOMPARE(rules.at(1).toMap().value(u"pattern"_s).toString(), u"src/**"_s);
		QCOMPARE(rules.at(2).toMap().value(u"pattern"_s).toString(), u"*"_s);
		QCOMPARE(rules.at(3).toMap().value(u"tool"_s).toString(), u"bash"_s);
		QCOMPARE(rules.at(3).toMap().value(u"pattern"_s).toString(), QString());

		const QVariantList reorderedRules{rules.at(3), rules.at(1), rules.at(0), rules.at(2)};
		f.editor.setPermissionAt({u"permission"_s}, reorderedRules);
		QVERIFY(f.editor.isDirty());
		QCOMPARE(f.editor.keysAt({u"permission"_s}), (QStringList{u"bash"_s, u"edit"_s}));
		QCOMPARE(f.editor.keysAt({u"permission"_s, u"edit"_s}), (QStringList{u"src/**"_s, u"*.lock"_s, u"*"_s}));
	}

	void reloadFromDiskGuardsReloadingFlagAndAbortsStaleReloadOnLoadFile()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open(u"/work"_s);
		QTRY_VERIFY(!f.editor.isLoading());
		QCOMPARE(f.editor.selectedFile(), u"ref.json"_s);

		f.stub.m_holdReload = true;
		f.editor.reloadFromDisk();
		QVERIFY(f.editor.isLoading());
		QVERIFY(f.backendConfig.isReloading());
		QTRY_VERIFY(f.stub.m_heldReload.has_value());

		// Switching profile mid-reload supersedes the in-flight reloadTask without issuing a stale get_config_files.
		const auto countConfigFilesOps = [&] {
			qsizetype count = 0;
			for(const QJsonObject& req : std::as_const(f.stub.m_requests))
			{
				if(req.value(u"op"_s).toString() == u"get_config_files"_s)
				{
					++count;
				}
			}
			return count;
		};
		const qsizetype filesOpsBeforeSwitch = countConfigFilesOps();
		f.editor.loadFile(u"ref.json.1.bak"_s);
		QTRY_VERIFY(!f.editor.isLoading());
		QCOMPARE(f.editor.selectedFile(), u"ref.json.1.bak"_s);
		QCOMPARE(f.editor.valueAt({u"model"_s}).toString(), u"openai/gpt-5"_s);
		QCOMPARE(countConfigFilesOps(), filesOpsBeforeSwitch + 1);

		f.stub.releaseReload();
		QTRY_VERIFY(!f.backendConfig.isReloading());
		QTest::qWait(50);
		QCOMPARE(countConfigFilesOps(), filesOpsBeforeSwitch + 1);
		QCOMPARE(f.editor.selectedFile(), u"ref.json.1.bak"_s);
		QCOMPARE(f.editor.valueAt({u"model"_s}).toString(), u"openai/gpt-5"_s);
	}

	void reloadFromDiskFallsBackToActiveWhenSelectedBackupDeletedExternally()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open(u"/work"_s);
		QTRY_VERIFY(!f.editor.isLoading());

		f.editor.loadFile(u"ref.json.1.bak"_s);
		QTRY_COMPARE(f.editor.selectedFile(), u"ref.json.1.bak"_s);
		QVERIFY(!f.editor.isSelectedFileActive());

		// Simulate external deletion of the selected .bak file before clicking Reload.
		f.stub.m_hasBackup = false;
		QSignalSpy toastSpy(&f.editor, &workspace::ConfigEditorController::toastRequested);
		f.editor.reloadFromDisk();
		QTRY_VERIFY(!f.editor.isLoading());
		QVERIFY(f.editor.errorText().isEmpty());
		QCOMPARE(f.editor.selectedFile(), u"ref.json"_s);
		QVERIFY(f.editor.isSelectedFileActive());
		QCOMPARE(f.editor.valueAt({u"model"_s}).toString(), u"anthropic/claude-sonnet-4"_s);
		QCOMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Reloaded ref.json"_s);
	}

	void variantOptionsMergesEditedAndBackendVariantsAndFallsBackToTopLevelModel()
	{
		EditorFixture f;
		f.stub.m_anthropicVariants = {u"medium"_s, u"high"_s, u"max"_s};
		f.stub.m_activeRaw = u"{\n"
		                     "  \"model\": \"anthropic/claude-sonnet-4#medium\",\n"
		                     "  \"provider\": {\n"
		                     "    \"anthropic\": {\n"
		                     "      \"models\": {\n"
		                     "        \"claude-sonnet-4\": {\n"
		                     "          \"variants\": {\n"
		                     "            \"custom\": {},\n"
		                     "            \"high\": {}\n"
		                     "          }\n"
		                     "        },\n"
		                     "        \"custom-only\": {\n"
		                     "          \"variants\": {\n"
		                     "            \"fast\": {},\n"
		                     "            \"deep\": {}\n"
		                     "          }\n"
		                     "        }\n"
		                     "      }\n"
		                     "    }\n"
		                     "  }\n"
		                     "}\n"_s;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open(u"/work"_s);
		QTRY_VERIFY(!f.editor.isLoading());
		QTRY_COMPARE(f.backendConfig.variantsOf(u"anthropic"_s, u"claude-sonnet-4"_s), (QStringList{u"medium"_s, u"high"_s, u"max"_s}));

		const auto fieldOf = [](const QVariantList& list, const QString& key) {
			QStringList result;
			for(const QVariant& item : list)
			{
				result.append(item.toMap().value(key).toString());
			}
			return result;
		};

		// Explicit model ref strips #variant and merges JSON variants before backend variants (deduplicated).
		const QVariantList mergedOptions = f.editor.variantOptions(u"anthropic/claude-sonnet-4#high"_s);
		const QStringList expectedMerged{u"custom"_s, u"high"_s, u"medium"_s, u"max"_s};
		QCOMPARE(fieldOf(mergedOptions, u"value"_s), expectedMerged);
		QCOMPARE(fieldOf(mergedOptions, u"label"_s), expectedMerged);

		// Empty modelRef falls back to top-level `model` (also stripping #variant).
		const QVariantList fallbackOptions = f.editor.variantOptions(u"   "_s);
		QCOMPARE(fieldOf(fallbackOptions, u"value"_s), expectedMerged);
		QCOMPARE(fieldOf(fallbackOptions, u"label"_s), expectedMerged);

		// Model defined only in edited JSON returns its variants.
		const QVariantList customOptions = f.editor.variantOptions(u"anthropic/custom-only"_s);
		const QStringList expectedCustom{u"fast"_s, u"deep"_s};
		QCOMPARE(fieldOf(customOptions, u"value"_s), expectedCustom);
		QCOMPARE(fieldOf(customOptions, u"label"_s), expectedCustom);

		// Unknown or malformed models return empty.
		QVERIFY(f.editor.variantOptions(u"anthropic/unknown"_s).isEmpty());
		QVERIFY(f.editor.variantOptions(u"noslash"_s).isEmpty());
		QVERIFY(f.editor.variantOptions(u"anthropic/"_s).isEmpty());
		QVERIFY(f.editor.variantOptions(u"/model"_s).isEmpty());
	}

	void agentOptionsPreferDisplayDescription()
	{
		EditorFixture f;
		f.stub.m_activeRaw = u"{\n"
		                     "  \"agent\": {\n"
		                     "    \"build\": { \"display_description\": \"Builder UI\" },\n"
		                     "    \"plan\": { \"description\": \"Planner\", \"display_description\": \"   \" },\n"
		                     "    \"rev\": { \"description\": \"For model\", \"display_description\": \"For users\" },\n"
		                     "    \"plain\": { \"description\": \"Only\" }\n"
		                     "  }\n"
		                     "}\n"_s;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open(u"/work"_s);
		QTRY_VERIFY(!f.editor.isLoading());

		QHash<QString, QString> shown;
		for(const QVariant& item : f.editor.agentOptions())
		{
			const QVariantMap m = item.toMap();
			shown.insert(m.value(u"value"_s).toString(), m.value(u"description"_s).toString());
		}
		QCOMPARE(shown.value(u"build"_s), u"Builder UI"_s);
		QCOMPARE(shown.value(u"plan"_s), u"Planner"_s);
		QCOMPARE(shown.value(u"rev"_s), u"For users"_s);
		QCOMPARE(shown.value(u"plain"_s), u"Only"_s);
		QCOMPARE(shown.value(u"explore"_s), u"Fast read-only exploration"_s);
	}

	void backendConfigDestructionWhileLoadAndLoadMcpInFlightDoesNotCrash()
	{
		FakeBackend fake;
		StubConfigServer stub(fake);
		stub.m_holdConfigAndMcp = true;
		workspace::Connection connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s);
		auto backendConfig = std::make_unique<workspace::BackendConfig>(connection);
		backendConfig->setCwd(u"/work"_s);
		connection.start();
		QTRY_VERIFY(connection.isConnected());

		const auto hasOp = [&](const QString& op) {
			for(const QJsonObject& req : std::as_const(stub.m_requests))
			{
				if(req.value(u"op"_s).toString() == op)
				{
					return true;
				}
			}
			return false;
		};
		QTRY_VERIFY(hasOp(u"get_config"_s) && hasOp(u"mcp_status"_s));

		// Destroy BackendConfig while both load() and loadMcp() are suspended, then close the connection
		// so ServerClient::failPending() resumes both coroutines synchronously against the freed pointer.
		backendConfig.reset();
		connection.backend().client().close();
		QCoreApplication::processEvents();
	}

	void getErrorsAreFixed_data()
	{
		QTest::addColumn<QString>("scenario");
		QTest::addColumn<QString>("op");
		for(const auto* op : {"initial", "locked", "switch", "active", "backup", "fallback"})
		{
			for(const auto* name : {"rejected", "path"})
				QTest::addRow("%s-%s", op, name) << QString::fromLatin1(name) << QString::fromLatin1(op);
		}
		QTest::newRow("fallback-ok") << u"ok"_s << u"fallback"_s;
		QTest::newRow("mixed-not-found") << u"mixed"_s << u"backup"_s;
	}

	void getErrorsAreFixed()
	{
		QFETCH(QString, scenario);
		QFETCH(QString, op);
		SaveRefusalFixture f;
		auto& e = f.editor;
		QTRY_VERIFY(f.connection.isConnected());
		const bool first = op == "initial"_L1;
		const bool locked = op == "locked"_L1;
		const bool fallback = op == "fallback"_L1;
		const bool success = scenario == "ok"_L1;
		const auto backup = f.stub.m_backupFile;
		if(locked) f.lockAndDiscard(true);
		else if(!first) f.load(u"{}"_s, {}, true);
		if(fallback || op == "backup"_L1)
		{
			e.loadFile(backup);
			QTRY_VERIFY(!e.isBusy() && e.selectedFile() == backup);
		}
		const auto raw = e.rawText();
		const auto selected = e.selectedFile();
		const auto fixed = u"Configuration is stale or unavailable. Keep a copy of your draft and reload."_s;
		bool unexpected = false;
		int shown = 0;
		const auto observer = connect(&e, &Editor::errorTextChanged, this, [&] {
			if(!e.errorText().isEmpty())
			{
				++shown;
				unexpected |= e.errorText() != fixed;
			}
		});
		const auto answer = f.fake.onRequest;
		const auto restore = qScopeGuard([&] { disconnect(observer); f.fake.onRequest = answer; });
		const auto before = f.calls(u"get_config_files"_s);
		const auto writes = f.calls(u"save_config_file"_s);
		QList<QJsonObject> reads;
		f.fake.onRequest = [&](const QJsonObject& request) {
			if(request.value(u"op"_s).toString() != "get_config_files"_L1)
			{
				answer(request);
				return;
			}
			reads.append(request);
			if(fallback && reads.size() == 1) f.fake.fail(request, u"read-marker"_s, u"not_found"_s);
			else if(success) answer(request);
			else if(scenario == "mixed"_L1)
			{
				f.fake.send({{u"kind"_s, u"response"_s}, {u"id"_s, request.value(u"id"_s)}, {u"ok"_s, false},
				             {u"code"_s, u"not_found"_s}, {u"result"_s, QJsonObject{}}});
			}
			else if(scenario == "path"_L1)
			{
				auto result = f.stub.snapshot(request.value(u"file"_s).toString(f.file));
				result.insert(u"env_status"_s, QJsonObject{{u"read-marker"_s, 1}});
				f.fake.respond(request, result);
			}
			else f.fake.fail(request, u"read-marker"_s, u"config_commit_unknown"_s);
		};
		if(first) e.open();
		else if(op == "switch"_L1) e.loadFile(backup);
		else e.reloadFromDisk();
		QTRY_VERIFY(!e.isBusy() && !reads.isEmpty());
		f.fake.onRequest = answer;
		QVERIFY(reads.size() == (fallback ? 2 : 1));
		if(first || locked) QVERIFY(!reads.first().contains(u"file"_s));
		else QVERIFY(reads.first().value(u"file"_s).toString() == (op == "active"_L1 ? f.file : backup));
		if(fallback) QVERIFY(!reads.last().contains(u"file"_s));
		QVERIFY(f.calls(u"reload_config"_s) == (op == "active"_L1 ? 1 : 0));
		QVERIFY(!unexpected && shown == (success ? 0 : 1));
		QVERIFY(success ? e.errorText().isEmpty() : e.errorText() == fixed);
		QVERIFY(f.toast.size() == (success ? 1 : 0) && f.saved.isEmpty());
		if(success) QVERIFY(f.toast.first().at(1).toString() == "Reloaded ref.json"_L1);
		QVERIFY(e.selectedFile() == (success ? f.file : selected));
		QVERIFY(e.rawText() == (success ? f.stub.m_activeRaw : raw));
		QVERIFY(e.canEdit() == (!first && !locked));
		if(first) e.save();
		f.barrier();
		QVERIFY(f.calls(u"get_config_files"_s) == before + reads.size() + 1);
		QVERIFY(f.calls(u"save_config_file"_s) == writes);
	}

	void failedLoadCannotCreate()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_rejectLoad = true;
		f.editor.open();
		QTRY_VERIFY(!f.editor.isBusy());
		QVERIFY(!f.editor.canEdit());
		const auto count = f.stub.m_requests.size();
		f.editor.save();
		QVERIFY(!f.editor.isBusy());
		QCOMPARE(f.stub.m_requests.size(), count);
		f.stub.m_rejectLoad = false;
		f.stub.m_activeExists = false;
		f.stub.m_activeRaw = u"{}\n"_s;
		for(const int copies : {0, 2})
		{
			f.stub.m_activeCopies = copies;
			f.editor.reloadFromDisk();
			QTRY_VERIFY(!f.editor.isBusy());
			QVERIFY(!f.editor.canEdit());
			f.editor.save();
			QVERIFY(!f.editor.isBusy());
		}
		f.stub.m_activeCopies = 1;
		f.editor.reloadFromDisk();
		QTRY_VERIFY(f.editor.canEdit());
		QVERIFY(!f.editor.isDirty() && !f.editor.selectedFileExists());
		f.editor.save();
		QTRY_VERIFY(f.editor.selectedFileExists());
		QCOMPARE(f.stub.m_requests.last().value(u"op"_s).toString(), u"save_config_file"_s);
		QVERIFY(!f.stub.m_requests.last().contains(u"expected_revision"_s));
		f.stub.m_rejectLoad = true;
		f.editor.loadFile(f.stub.m_backupFile);
		QTRY_VERIFY(!f.editor.isBusy());
		QCOMPARE(f.editor.selectedFile(), u"ref.json"_s);
		QVERIFY(f.editor.canEdit());
		f.editor.setStringAt({u"model"_s}, u"p/local"_s);
		QSignalSpy reconnect(&f.connection, &workspace::Connection::connected);
		f.fake.socket()->close();
		QTRY_VERIFY(!reconnect.isEmpty());
		QVERIFY(f.editor.isDirty() && !f.editor.canEdit());
		f.editor.save();
		QVERIFY(!f.editor.isBusy());
		QCOMPARE(f.editor.valueAt({u"model"_s}).toString(), u"p/local"_s);
	}

	void missingUnlinkUsesActive()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_backupFile = u"team.json"_s;
		f.stub.m_backupExists = false;
		f.stub.m_backupRaw = u"{}"_s;
		f.stub.m_backupSubscription = QJsonObject{{u"url"_s, u"https://example.org/team"_s}};
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/active"_s}};
		f.stub.m_scripts[f.stub.m_backupFile].status = u"drift"_s;
		f.editor.loadFile(f.stub.m_backupFile);
		QTRY_COMPARE(f.editor.editStatus(), u"drift"_s);
		QVERIFY(!f.editor.canEdit());
		const auto expected = f.stub.revision(f.stub.m_backupFile);
		f.editor.unlinkSubscription(f.stub.m_backupFile);
		QTRY_VERIFY(!f.editor.isBusy());
		QCOMPARE(f.stub.m_requests.last().value(u"expected_revision"_s).toString(), expected);
		QCOMPARE(f.editor.selectedFile(), u"ref.json"_s);
		QVERIFY(f.editor.isSelectedFileActive() && f.editor.isSelectedFileSubscribed() && f.editor.canEdit());
		QCOMPARE(f.editor.rawText(), f.stub.m_activeRaw);
		QVERIFY(f.editor.errorText().isEmpty());
	}

	void leafRemovalKeepsSiblingUpdates()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_activeRaw = uR"({"retry":{"max_delay":2}})"_s;
		f.stub.m_scripts[u"ref.json"_s].preview = f.stub.m_activeRaw;
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		const QStringList leaf{u"retry"_s, u"max_delay"_s};
		f.editor.removeAt(leaf);
		QVERIFY(f.editor.contains({u"retry"_s}));
		f.editor.resetOverrides(f.editor.resetTarget({QVariant(leaf)}), false);
		QTRY_VERIFY(f.editor.canUndoReset());
		QCOMPARE(f.editor.valueAt(leaf).toInt(), 2);
		f.editor.setValueAt(leaf, {});
		QVERIFY(f.editor.contains({u"retry"_s}));
		QCOMPARE(f.editor.subscriptionChanges().first().toMap().value(u"path"_s).toStringList(), leaf);
		f.editor.removeAt({u"retry"_s});
		QVERIFY(!f.editor.contains({u"retry"_s}));
	}

	void atomicParentReturnsAfterNeutralPreview()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_activeRaw = uR"({"x":{"a":1,"b":1},"y":9})"_s;
		const auto file = u"ref.json"_s;
		f.stub.m_scripts[file].changes = {change(u"x"_s, u"X"_s), change(u"y"_s, u"Y"_s)};
		const auto upstream = uR"({"x":{"a":1,"b":2},"y":1})"_s;
		f.stub.m_scripts[file].preview = upstream;
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		const QStringList leaf{u"x"_s, u"b"_s};
		f.editor.setValueAt(leaf, 2);
		f.editor.resetOverrides(f.editor.resetGroup({u"y"_s}), false);
		QTRY_VERIFY(f.editor.canUndoReset());
		QVERIFY(f.editor.subscriptionChanges().isEmpty());
		f.editor.setValueAt(leaf, 3);
		f.editor.setValueAt({u"x"_s, u"a"_s}, 4);
		const auto edited = f.editor.rawText();
		QCOMPARE(f.editor.subscriptionChanges().size(), 1);
		QVERIFY(!f.editor.resetTarget({QVariant(leaf)}).value(u"available"_s).toBool());
		f.editor.undoReset(false);
		QVERIFY(f.editor.rawText() == upstream);
		f.editor.undoReset(false);
		QCOMPARE(f.editor.valueAt({u"y"_s}).toInt(), 9);
		f.editor.undoReset(true);
		f.editor.undoReset(true);
		QVERIFY(f.editor.rawText() == edited);
		f.editor.undoReset(false);
		f.editor.setValueAt(leaf, 5);
		QVERIFY(!f.editor.canRedoReset());
		const auto group = f.editor.resetGroup({u"x"_s});
		QVERIFY(group.value(u"ids"_s).toStringList() == QStringList{u"X"_s});
		QVERIFY(group.value(u"draftPaths"_s).toList().isEmpty());
		f.editor.resetOverrides(group, false);
		QTRY_VERIFY(f.editor.rawText() == upstream);
		const auto request = f.stub.m_requests.last();
		QVERIFY(request.value(u"release_ids"_s).toArray() == QJsonArray{u"Y"_s});
		const auto target = request.value(u"target"_s).toObject();
		QVERIFY(target.value(u"ids"_s).toArray() == QJsonArray{u"X"_s});
		QVERIFY(target.value(u"draft_paths"_s) == QJsonArray{});
		f.editor.setValueAt(leaf, 3);
		QCOMPARE(f.editor.resetGroup({u"x"_s}).value(u"draftPaths"_s).toList(), QVariantList{QVariant(leaf)});
		f.editor.save();
		QTRY_VERIFY(!f.editor.isDirty());
		QVERIFY((f.stub.m_requests.last().value(u"release_ids"_s).toArray() == QJsonArray{u"Y"_s, u"X"_s}));
	}

	void scalarCannotReleaseHiddenChange()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_activeRaw = uR"({"n":2,"agent":{"a":{}}})"_s;
		auto& script = f.stub.m_scripts[u"ref.json"_s];
		script.changes = {change(u"n"_s, u"N"_s), hiddenChange(u"H"_s)};
		script.preview = uR"({"n":1,"agent":{"a":{"permission":{"*":"ask"}}}})"_s;
		script.previewRelease = QJsonArray{u"N"_s, u"H"_s};
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		const auto before = f.editor.subscriptionChanges();
		const auto count = f.stub.m_requests.size();
		f.editor.resetOverrides(f.editor.resetGroup({u"n"_s}), false);
		QTRY_COMPARE(f.stub.m_requests.size(), count + 1);
		QTRY_VERIFY(!f.editor.isLoading());
		QVERIFY(f.editor.property("resetReview").toMap().isEmpty());
		QVERIFY(!f.editor.errorText().isEmpty() && !f.editor.canUndoReset());
		QVERIFY(f.editor.subscriptionChanges() == before && f.editor.rawText() == f.stub.m_activeRaw);
		f.editor.setValueAt({u"other"_s}, 2);
		f.editor.save();
		QTRY_VERIFY(!f.editor.isDirty());
		QVERIFY(!f.stub.m_requests.last().contains(u"release_ids"_s));
	}

	void resetKeepsUnreleasedIds()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_activeRaw = uR"({"a":9,"b":9,"c":1})"_s;
		auto& script = f.stub.m_scripts[u"ref.json"_s];
		script.changes = {change(u"a"_s, u"pin-a"_s), change(u"b"_s, u"pin-b"_s)};
		script.preview = uR"({"a":1,"b":1,"c":2})"_s;
		script.previewChanges = {change(u"a"_s, u"pin-a"_s)}; // Cannot retain a released ID.
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		f.editor.setValueAt({u"b"_s}, 1);
		f.editor.setValueAt({u"c"_s}, 2);
		const auto before = f.editor.rawText();
		f.editor.resetOverrides(f.editor.resetGroup({u"a"_s}), false);
		QTRY_VERIFY(!f.editor.isBusy());
		QCOMPARE(f.editor.rawText(), before);
		QVERIFY(!f.editor.errorText().isEmpty() && !f.editor.canUndoReset());
		script.previewChanges = {change(u"c"_s)};
		f.editor.resetOverrides(f.editor.resetGroup({u"a"_s}), false);
		QTRY_VERIFY(f.editor.canUndoReset());
		f.editor.setValueAt({u"c"_s}, 1);
		QVERIFY(f.editor.subscriptionChanges().isEmpty());
		f.editor.setValueAt({u"b"_s}, 7);
		f.editor.undoReset(false);
		QCOMPARE(f.editor.rawText(), script.preview);
		f.editor.undoReset(false);
		QCOMPARE(f.editor.valueAt({u"a"_s}).toInt(), 9);
		f.editor.undoReset(true);
		f.editor.undoReset(true);
		QCOMPARE(f.editor.valueAt({u"b"_s}).toInt(), 7);
		const auto target = f.editor.resetGroup({u"b"_s});
		QCOMPARE(target.value(u"ids"_s).toStringList(), QStringList{u"pin-b"_s});
		QVERIFY(target.value(u"draftPaths"_s).toList().isEmpty());
		script.preview = uR"({"a":1,"b":1,"c":1})"_s;
		script.previewChanges = {};
		f.editor.resetOverrides(target, false);
		QTRY_COMPARE(f.editor.rawText(), script.preview);
		QCOMPARE(f.stub.m_requests.last().value(u"release_ids"_s).toArray(), QJsonArray{u"pin-a"_s});
		QCOMPARE(f.stub.m_requests.last().value(u"target"_s).toObject().value(u"ids"_s).toArray(), QJsonArray{u"pin-b"_s});
		f.editor.save();
		QTRY_VERIFY(!f.editor.isDirty());
		QCOMPARE(f.stub.m_requests.last().value(u"release_ids"_s).toArray(), (QJsonArray{u"pin-a"_s, u"pin-b"_s}));
	}

	void permissionProjectionAndLiteralKeys()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeRaw = uR"({"permission":{"bash":" DENY ","edit":"ask"},"agent":{"a":{"permission":{"bash":"NO","edit":"ask"},"options":{"":1," ":2," k ":3}}}})"_s;
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		for(const QStringList& path : {QStringList{u"permission"_s}, QStringList{u"agent"_s, u"a"_s, u"permission"_s}})
		{
			auto rows = f.editor.permissionAt(path).toList();
			QCOMPARE(rows.size(), 2);
			auto edit = rows.last().toMap();
			edit.insert(u"action"_s, u"allow"_s);
			rows.last() = edit;
			f.editor.setPermissionAt(path, rows);
			QCOMPARE(f.editor.valueAt(path + QStringList{u"bash"_s}).toString(), u"deny"_s);
			const auto previous = f.editor.rawText();
			rows.append(rows.first());
			f.editor.setPermissionAt(path, rows);
			QCOMPARE(f.editor.rawText(), previous);
		}
		const QStringList options{u"agent"_s, u"a"_s, u"options"_s};
		auto entries = f.editor.orderedEntriesAt(options);
		entries.append(QVariantMap{{u"key"_s, u"k"_s}, {u"json"_s, u"4"_s}});
		f.editor.setOrderedObjectAt(options, entries);
		QCOMPARE(f.editor.keysAt(options), (QStringList{u""_s, u" "_s, u" k "_s, u"k"_s}));
	}

	void configOverridesResetLatest()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org"_s}};
		f.stub.m_scripts[u"ref.json"_s].changes = QJsonArray{QJsonObject{{u"id"_s, u"saved"_s}, {u"path"_s, QJsonArray{u"a.b"_s}},
		                                          {u"kind"_s, u"set"_s}, {u"blocked"_s, false}}};
		f.stub.m_activeRaw = f.stub.m_scripts[u"ref.json"_s].preview = u"{\"a.b\":9}"_s;
		f.editor.open();
		QTRY_VERIFY(f.editor.isSelectedFileSubscribed());
		QSignalSpy saved(&f.editor, &workspace::ConfigEditorController::saved);
		QSignalSpy failed(&f.editor, &workspace::ConfigEditorController::saveFailed);
		const auto count = f.stub.m_requests.size();
		f.editor.save();
		QVERIFY(f.editor.setMode(u"json"_s));
		f.editor.save();
		QVERIFY(!f.editor.isBusy());
		QCOMPARE(f.stub.m_requests.size(), count);
		const auto target = f.editor.resetTarget({QVariant(QStringList{u"a.b"_s})});
		f.editor.resetOverrides(target, false);
		QTRY_VERIFY(f.editor.isDirty());
		QCOMPARE(f.stub.m_requests.size(), count + 1);
		QCOMPARE(f.stub.m_requests.last().value(u"op"_s).toString(), u"preview_config_reset"_s);
		QCOMPARE(f.stub.m_requests.last().value(u"target"_s).toObject().value(u"ids"_s).toArray(), QJsonArray{u"saved"_s});
		QVERIFY(f.editor.subscriptionChanges().isEmpty());
		QVERIFY(saved.isEmpty());
		f.editor.undoReset(false);
		QVERIFY(!f.editor.isDirty());
		QCOMPARE(f.editor.subscriptionChanges().size(), 1);
		f.editor.undoReset(true);
		QVERIFY(f.editor.isDirty());
		f.editor.discard();
		QVERIFY(!f.editor.isDirty());
		f.stub.m_scripts[u"ref.json"_s].preview = u"{\"a.b\":10}"_s;
		f.editor.resetOverrides({}, true);
		QTRY_VERIFY(f.editor.rawText() == f.stub.m_scripts[u"ref.json"_s].preview);
		QVERIFY(f.stub.m_activeRaw != f.stub.m_scripts[u"ref.json"_s].preview);
		// Over the server's depth limit, but still valid JSON for the editor.
		const auto rejected = uR"({"a.b":7,"deep":)"_s + QString(65, u'[') + u'0' + QString(65, u']') + u'}';
		f.editor.setRawText(rejected);
		f.stub.m_scripts[u"ref.json"_s].savedChanges = QJsonArray{change(u"a.b"_s, u"new"_s)};
		f.stub.m_rejectSave = true;
		f.editor.save();
		QTRY_COMPARE(failed.count(), 1);
		QVERIFY(!f.editor.errorText().contains(u"do-not-echo"_s));
		QVERIFY(f.editor.errorText().contains(u"rejected"_s));
		QVERIFY(f.editor.canEdit());
		QCOMPARE(f.editor.rawText(), rejected);
		QCOMPARE(f.stub.m_requests.last().value(u"content"_s).toString(), rejected);
		QVERIFY(f.editor.canUndoReset());
		QVERIFY(f.editor.isDirty());
		QVERIFY(saved.isEmpty());
		f.stub.m_rejectSave = false;
		f.editor.setRawText(uR"({"a.b":8})"_s);
		f.editor.save();
		QTRY_COMPARE(saved.count(), 1);
		QCOMPARE(f.stub.m_requests.last().value(u"expected_revision"_s).toString(), u"ref.json:1"_s);
		QCOMPARE(f.stub.m_requests.last().value(u"release_ids"_s).toArray(), QJsonArray{u"saved"_s});
		QCOMPARE(f.stub.m_activeRaw, uR"({"a.b":8})"_s);
		QVERIFY(!f.editor.isDirty());
		QVERIFY(f.editor.isSelectedFileSubscribed());
	}

	void saveReceiptMatchesDraft_data()
	{
		QTest::addColumn<QString>("scenario");
		QTest::addColumn<QString>("draft");
		QTest::addColumn<QString>("returned");
		QTest::addColumn<bool>("accept");
		const auto old = uR"({"n":0.10000000000000001})"_s;
		const auto next = uR"({"n":0.1})"_s;
		QTest::newRow("old-get") << u"same"_s << next << old << false;
		QTest::newRow("new-revision-old-text") << u"new"_s << next << old << false;
		QTest::newRow("folded") << u"new"_s << old << next << false;
		QTest::newRow("rules") << u"new"_s << uR"({"delay":{"a":1,"b":2}})"_s << uR"({"delay":{"b":2,"a":1}})"_s << false;
		QTest::newRow("array-order") << u"new"_s << uR"({"a":[1,2]})"_s << uR"({"a":[2,1]})"_s << false;
		QTest::newRow("integer") << u"new"_s << uR"({"mcp":{"m":{"timeout":1000.0}}})"_s
		                         << uR"({"mcp":{"m":{"timeout":1000}}})"_s << false;
		QTest::newRow("payload") << u"new"_s << uR"({"agent":{"a":{"custom":1e0}}})"_s
		                         << uR"({"agent":{"a":{"custom":1}}})"_s << false;
		QTest::newRow("temperature") << u"new"_s << uR"({"agent":{"a":{"temperature":1e0}}})"_s
		                             << uR"({"agent":{"a":{"temperature":1}}})"_s << true;
		QTest::newRow("ordinary") << u"same"_s << uR"({"b":1,"n":1.00e3})"_s << uR"({"n":1000,"b":1})"_s << true;
		QTest::newRow("comment") << u"same"_s << next + u" // note"_s << next << true;
		QTest::newRow("reformatted") << u"new"_s << next << next + u'\n' << true;
		QTest::newRow("non-ready") << u"drift"_s << next << next << false;
		QTest::newRow("changed-mark") << u"changed"_s << next + u'\n' << next << false;
		QTest::newRow("release-old-get") << u"release-old"_s << next << next << false;
		QTest::newRow("release-old-id") << u"release-reused"_s << next << next << false;
		QTest::newRow("release-only") << u"release"_s << next << next << true;
		QTest::newRow("release-repin") << u"release-new"_s << old << old << true;
		QTest::newRow("local-comment") << u"local"_s << u"{} // note\n"_s << u"{}\n"_s << false;
		QTest::newRow("local-crlf") << u"local"_s << u"{}\r\n"_s << u"{}\n"_s << false;
		QTest::newRow("local-missing-lf") << u"local"_s << next << next << false;
		QTest::newRow("local-exact") << u"local"_s << u"{} // note\r\n"_s << u"{} // note\r\n"_s << true;
		QTest::newRow("local-create") << u"local-create"_s << next << next + u'\n' << true;
	}

	void saveReceiptMatchesDraft()
	{
		QFETCH(QString, scenario);
		QFETCH(QString, draft);
		QFETCH(QString, returned);
		QFETCH(bool, accept);
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		const bool local = scenario.startsWith(u"local"_s);
		const bool release = scenario.startsWith(u"release"_s);
		const bool same = scenario == "same"_L1 || scenario == "changed"_L1 || scenario == "release-old"_L1;
		const auto file = u"ref.json"_s;
		if(!local)
		{
			f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		}
		f.stub.m_activeExists = scenario != "local-create"_L1;
		f.stub.m_activeRaw = release ? uR"({"n":0.1})"_s : same ? returned : u"{}"_s;
		if(release || scenario == "changed"_L1)
		{
			f.stub.m_scripts[file].changes = {change(u"n"_s, u"N"_s)};
			f.stub.m_scripts[file].preview = f.stub.m_activeRaw;
		}
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		QVERIFY(f.editor.setMode(u"json"_s));
		if(release)
		{
			f.editor.resetOverrides(f.editor.resetGroup({u"n"_s}), false);
			QTRY_VERIFY(f.editor.canUndoReset());
		}
		f.editor.setRawText(draft);
		QVERIFY(f.editor.isDirty());
		f.stub.m_activeRaw = returned;
		f.stub.m_activeExists = true;
		if(!same)
		{
			++f.stub.m_scripts[file].generation;
		}
		if(scenario == "drift"_L1)
		{
			f.stub.m_scripts[file].status = scenario;
		}
		if(scenario == "changed"_L1 || scenario == "release-new"_L1)
		{
			f.stub.m_scripts[file].changes = {change(u"n"_s, u"new"_s)};
		}
		if(scenario == "release"_L1)
		{
			f.stub.m_scripts[file].changes = {};
		}
		const auto snapshot = f.stub.snapshot(file);
		f.stub.m_scripts[file].generation = 1;
		f.stub.m_scripts[file].saveReply = snapshot;
		QSignalSpy saved(&f.editor, &workspace::ConfigEditorController::saved);
		QSignalSpy failed(&f.editor, &workspace::ConfigEditorController::saveFailed);
		QSignalSpy toast(&f.editor, &workspace::ConfigEditorController::toastRequested);
		const auto count = f.stub.m_requests.size();
		f.editor.save();
		QTRY_COMPARE(f.stub.m_requests.size(), count + 1);
		QVERIFY(f.stub.m_requests.last().value(u"op"_s) == u"save_config_file"_s);
		QTRY_COMPARE(saved.size() + failed.size(), 1);
		QCOMPARE(saved.size(), accept ? 1 : 0);
		QCOMPARE(f.editor.canEdit(), accept);
		QCOMPARE(f.editor.isDirty(), !accept);
		QVERIFY(f.editor.rawText() == (accept ? returned : draft));
		if(!accept)
		{
			QVERIFY(toast.isEmpty());
			QCOMPARE(f.editor.canUndoReset(), release);
			f.editor.save();
			QVERIFY(!f.editor.isBusy());
			f.editor.discard();
			f.editor.reloadFromDisk();
			QTRY_VERIFY(!f.editor.isBusy());
			QCOMPARE(f.stub.m_requests.size(), count + 2);
		}
	}

	void emptyCodeSaveNeedsRead_data()
	{
		QTest::addColumn<QString>("scenario");
		QTest::addColumn<bool>("local");
		for(const auto* name : {"clean", "negative", "save-error", "save-code", "error", "code"})
		{
			QTest::addRow("local-%s", name) << QString::fromLatin1(name) << true;
			QTest::addRow("subscription-%s", name) << QString::fromLatin1(name) << false;
		}
	}

	void emptyCodeSaveNeedsRead()
	{
		QFETCH(QString, scenario);
		QFETCH(bool, local);
		SaveRefusalFixture f;
		if(scenario == "error"_L1 || scenario == "code"_L1)
		{
			f.probeRead(local, scenario);
			return;
		}
		f.prepare(local);
		const auto count = f.fake.requests().size();
		const auto answer = f.fake.onRequest;
		const auto restore = qScopeGuard([&] { f.fake.onRequest = answer; });
		f.fake.onRequest = [&](const QJsonObject& request) {
			if(request.value(u"op"_s).toString() != "save_config_file"_L1) answer(request);
		};
		f.editor.save();
		QTRY_VERIFY(f.fake.requests().size() == count + 1);
		const auto request = f.fake.requests().last();
		f.checkWrite(request, f.draft);
		f.fake.onRequest = answer;
		QJsonObject frame{{u"kind"_s, u"response"_s}, {u"id"_s, request.value(u"id"_s)}, {u"ok"_s, scenario != "negative"_L1}};
		if(scenario == "negative"_L1)
		{
			frame.insert(u"code"_s, u""_s);
			frame.insert(u"error"_s, u"do-not-echo"_s);
			frame.insert(u"result"_s, QJsonValue::Null);
		}
		else
		{
			f.stub.m_activeRaw = request.value(u"content"_s).toString();
			f.stub.m_activeExists = true;
			if(!local)
			{
				++f.script.generation;
				f.script.changes = {change(u"x"_s, u"new"_s)};
			}
			frame.insert(u"result"_s, f.stub.snapshot(f.file));
			if(scenario != "clean"_L1) frame.insert(scenario.mid(5), u""_s);
		}
		f.fake.send(frame);
		QTRY_VERIFY(f.saved.size() + f.failed.size() == 1);
		if(scenario == "clean"_L1)
		{
			QVERIFY(f.saved.size() == 1 && f.toast.size() == 1 && !f.editor.isDirty() && f.editor.canEdit());
		}
		else
		{
			f.checkRefusal();
			QVERIFY(!f.editor.canEdit());
			QVERIFY(f.editor.errorText() == "Save outcome unknown. Keep a copy and reload before retrying."_L1);
			f.editor.save();
			QVERIFY(!f.editor.isBusy() && f.failed.size() == 2);
		}
		f.barrier();
		QVERIFY(f.fake.requests().size() == count + 2 && f.calls(u"save_config_file"_s) == 1);
	}

	void invalidReadKeepsGate_data()
	{
		QTest::addColumn<QString>("scenario");
		QTest::addColumn<bool>("local");
		for(const auto* name : {"array", "scalar", "missing-parsed", "null", "contradiction", "inactive", "missing", "duplicate", "named"})
		{
			QTest::addRow("local-%s", name) << QString::fromLatin1(name) << true;
			QTest::addRow("subscription-%s", name) << QString::fromLatin1(name) << false;
		}
	}

	void invalidReadKeepsGate()
	{
		QFETCH(QString, scenario);
		QFETCH(bool, local);
		SaveRefusalFixture f;
		f.probeRead(local, scenario);
	}

	void readOwnerAndSelection_data()
	{
		QTest::addColumn<QString>("scenario");
		for(const auto* name : {"environment", "wrong", "draft", "superseded", "active", "repair", "create"})
			QTest::newRow(name) << QString::fromLatin1(name);
	}

	void readOwnerAndSelection()
	{
		QFETCH(QString, scenario);
		ResetFixture f;
		f.load(u"{}"_s, {}, true);
		auto& e = f.editor;
		const auto backup = f.stub.m_backupFile;
		const auto answer = f.fake.onRequest;
		const auto restore = qScopeGuard([&] { f.fake.onRequest = answer; });
		const auto count = f.fake.requests().size();
		f.fake.onRequest = [&](const QJsonObject& request) {
			if(request.value(u"op"_s).toString() != "get_config_files"_L1) answer(request);
		};
		const bool initial = scenario == "active"_L1 || scenario == "repair"_L1 || scenario == "create"_L1;
		if(initial) e.open();
		else e.loadFile(backup);
		QTRY_VERIFY(f.fake.requests().size() == count + 1);
		const auto request = f.fake.requests().last();
		QVERIFY(initial ? !request.contains(u"file"_s) : request.value(u"file"_s).toString() == backup);
		f.fake.onRequest = answer;
		if(scenario == "create"_L1) f.stub.m_activeExists = false;
		if(scenario == "repair"_L1) f.stub.m_activeRaw = u"{"_s;
		const bool useActive = scenario == "wrong"_L1 || scenario == "repair"_L1 || scenario == "create"_L1;
		auto body = f.stub.snapshot(useActive ? f.file : backup);
		if(scenario == "environment"_L1) body.insert(u"env_status"_s, QJsonObject{{u"key"_s, 1}});
		if(scenario == "active"_L1)
		{
			auto row = body.value(u"files"_s).toArray().at(1).toObject();
			row.insert(u"active"_s, true);
			row.remove(u"is_external"_s);
			body.insert(u"files"_s, QJsonArray{row});
			body.remove(u"warnings"_s);
			body.remove(u"project_overrides"_s);
			body.insert(u"future"_s, 1);
		}
		if(scenario == "draft"_L1) e.setRawText(u"{ }"_s);
		if(scenario == "superseded"_L1) e.loadFile(f.file);
		f.fake.respond(request, body);
		f.barrier();
		QTRY_VERIFY(!e.isBusy());
		QVERIFY(e.canEdit() && e.selectedFile() == (scenario == "active"_L1 ? backup : f.file));
		QVERIFY(e.rawText() == (scenario == "draft"_L1 ? u"{ }"_s : scenario == "active"_L1 ? f.stub.m_backupRaw : f.stub.m_activeRaw));
		if(scenario == "repair"_L1) QVERIFY(e.mode() == "json"_L1 && !e.parseError().isEmpty());
		if(scenario == "create"_L1) QVERIFY(!e.selectedFileExists());
		if(scenario == "environment"_L1 || scenario == "wrong"_L1) QVERIFY(!e.errorText().isEmpty());
		QVERIFY(f.calls(u"save_config_file"_s) == 0 && f.calls(u"preview_config_reset"_s) == 0);
	}

	void readExitOwnership_data()
	{
		scenarios({"point", "active", "backup", "locked-fail", "locked-fresh", "old-error", "reset", "edit",
		           "plain-point", "plain-active", "plain-backup"});
	}

	void readExitOwnership()
	{
		QFETCH(QString, scenario);
		const bool active = scenario.endsWith("active"_L1), backup = scenario.endsWith("backup"_L1);
		const bool locked = scenario.startsWith("locked-"_L1), refused = scenario == "locked-fail"_L1;
		const bool reset = scenario == "reset"_L1, edit = scenario == "edit"_L1;
		const bool takeover = !reset && !edit && !scenario.startsWith("plain-"_L1);
		SaveRefusalFixture f;
		auto& e = f.editor;
		const auto read = u"get_config_files"_s, write = u"save_config_file"_s;
		const auto other = f.stub.m_backupFile;
		f.stub.m_backupRaw = uR"({"x":0})"_s;
		if(locked) f.lockAndDiscard(false);
		else f.load(uR"({"x":1})"_s, {}, true);
		QVERIFY(!QTest::currentTestFailed());
		if(backup)
		{
			e.loadFile(other);
			QTRY_VERIFY(!e.isBusy() && e.selectedFile() == other);
		}
		QVERIFY(e.writable() && e.canEdit() == !locked && !e.isDirty() && !e.isBusy());
		QVERIFY(e.selectedFile() == (backup ? other : f.file) && e.isSelectedFileActive() == !backup);
		QVERIFY(e.rawText() == (backup ? f.stub.m_backupRaw : f.stub.m_activeRaw));
		QVERIFY(e.isSelectedFileSubscribed() == locked && e.subscriptionChanges().size() == (locked ? 1 : 0));
		QVERIFY(e.warnings().isEmpty() && e.parseError().isEmpty() && e.errorText().isEmpty());
		QVERIFY(!e.canUndoReset() && !e.canRedoReset() && e.resetReview().isEmpty());
		QVERIFY(f.saved.isEmpty() && f.toast.isEmpty() && f.failed.size() == (locked ? 2 : 0));
		QCOMPARE(f.calls(write), locked ? 1 : 0);

		// Freeze B and C independently, including two distinct ready revisions on the locked path.
		const auto bFile = active || locked ? f.file : other;
		const auto cFile = active ? other : f.file;
		const auto bRaw = uR"({"x":2})"_s, cRaw = uR"({"x":3})"_s, draft = u"{\"x\":4}\n"_s;
		if(locked)
		{
			QCOMPARE(f.stub.m_scripts.value(f.file).generation, 1);
			f.stub.m_scripts[f.file].changes = {};
			++f.stub.m_scripts[f.file].generation;
		}
		if(bFile == f.file) f.stub.m_activeRaw = bRaw;
		else f.stub.m_backupRaw = bRaw;
		auto b = f.stub.snapshot(bFile);
		const QStringList marker{u"read-marker"_s};
		b.insert(u"warnings"_s, QJsonArray::fromStringList(marker));
		if(locked) ++f.stub.m_scripts[f.file].generation;
		if(cFile == f.file) f.stub.m_activeRaw = cRaw;
		else f.stub.m_backupRaw = cRaw;
		const auto c = f.stub.snapshot(cFile);
		const auto cRevision = f.stub.revision(cFile);

		QSignalSpy files(&e, &Editor::filesChanged), edits(&e, &Editor::draftEditsChanged);
		QSignalSpy raw(&e, &Editor::rawTextChanged), errors(&e, &Editor::errorTextChanged);
		struct State
		{
			QString file, text, error;
			QStringList warnings;
			QVariantList marks;
			int revision;
			quint64 serial;
			bool editable, dirty, undo, redo, review;
			qsizetype files, edits, raw, errors, toast, saved, failed;
			bool operator==(const State&) const = default;
		};
		const auto state = [&] {
			return State{e.selectedFile(), e.rawText(), e.errorText(), e.warnings(), e.subscriptionChanges(),
			             e.revision(), e.draftSerial(), e.canEdit(), e.isDirty(), e.canUndoReset(), e.canRedoReset(),
			             !e.resetReview().isEmpty(), files.size(), edits.size(), raw.size(), errors.size(),
			             f.toast.size(), f.saved.size(), f.failed.size()};
		};
		const auto initial = state();
		State afterAction{};
		const auto start = f.fake.requests().size();
		const auto answer = f.fake.onRequest;
		QList<QJsonObject> held;
		QString busy;
		bool started = false, enteredIdle = false, leftLoading = false;
		int exits = 0;
		QObject observer;
		connect(&e, &Editor::busyStateChanged, &observer, [&] {
			busy += e.isSaving() ? u'S' : e.isLoading() ? u'L' : u'-';
		});
		QMetaObject::Connection exit;
		exit = connect(&e, &Editor::busyStateChanged, &observer, [&] {
			if(e.isLoading())
			{
				started = true;
				return;
			}
			if(!started) return;
			disconnect(exit);
			++exits;
			enteredIdle = busy == "L-"_L1 && !e.isBusy() && e.writable() && state() == initial;
			if(takeover) e.loadFile(cFile);
			else if(reset) e.reset();
			else if(edit) e.setRawText(draft);
			afterAction = state();
			leftLoading = e.isBusy() && e.isLoading() && !e.isSaving();
		});
		const auto cleanup = qScopeGuard([&] {
			disconnect(&e, nullptr, &observer, nullptr);
			f.fake.onRequest = answer;
		});
		f.fake.onRequest = [&](const QJsonObject& request) {
			if(request.value(u"op"_s) == read && request.value(u"cwd"_s).toString() == "/work"_L1)
				held.append(request);
			else
				answer(request);
		};

		// Check the wire log, not the stub's subset. Only barriers omit cwd;
		// active reload also dispatches mcp_status before its Get.
		const auto traffic = [&](int reads, int barriers) {
			const auto requests = f.fake.requests().mid(start);
			const int prefix = active ? 2 : 0;
			if(held.size() != reads || requests.size() != prefix + reads + barriers) return false;
			if(active && (requests.at(0).value(u"op"_s).toString() != "reload_config"_L1
			              || requests.at(1).value(u"op"_s).toString() != "mcp_status"_L1)) return false;
			QList<QJsonValue> ids;
			for(const auto& r : requests)
			{
				const auto id = r.value(u"id"_s);
				if(id.toInteger() <= 0 || ids.contains(id)) return false;
				ids.append(id);
			}
			for(int i = 0; i < reads; ++i)
			{
				const auto r = requests.at(prefix + i);
				if(r != held.at(i) || r.value(u"op"_s) != read) return false;
				if(i == 0 && locked)
				{
					if(r.contains(u"file"_s)) return false;
				}
				else if(r.value(u"file"_s) != (i == 0 ? bFile : cFile)) return false;
			}
			for(int i = 0; i < barriers; ++i)
			{
				const auto r = requests.at(prefix + reads + i);
				if(r.value(u"op"_s) != read || r.contains(u"cwd"_s) || r.value(u"file"_s) != f.file) return false;
			}
			return true;
		};

		if(active || backup || locked) e.reloadFromDisk();
		else e.loadFile(bFile);
		QTRY_COMPARE(held.size(), 1);
		QVERIFY(traffic(1, 0) && busy == "L"_L1 && e.isLoading() && !e.isSaving());
		const auto first = held.first();
		if(scenario == "old-error"_L1) f.fake.fail(first, u"refused"_s, u"config_commit_unknown"_s);
		else f.fake.respond(first, b);
		QTRY_COMPARE(exits, 1);
		QVERIFY(enteredIdle && leftLoading == takeover);
		if(!reset && !edit) QVERIFY(afterAction == initial);
		if(edit) QVERIFY(afterAction.dirty && afterAction.serial > initial.serial && afterAction.errors == 0);
		if(takeover)
		{
			QTRY_COMPARE(held.size(), 2);
			QVERIFY(traffic(2, 0));
		}
		f.barrier();
		QVERIFY(!QTest::currentTestFailed() && traffic(takeover ? 2 : 1, 1));
		if(takeover)
		{
			// Capture the gap before C can mask a stale installation, unlock or error.
			const bool stillLoading = busy == "L-L"_L1 && e.isLoading() && !e.isSaving() && e.isBusy();
			const auto pending = state();
			const auto second = held.last();
			if(refused) f.fake.fail(second, u"refused"_s, u"config_commit_unknown"_s);
			else f.fake.respond(second, c);
			f.barrier();
			QVERIFY(!QTest::currentTestFailed() && traffic(2, 2));
			QVERIFY(stillLoading && pending.editable == initial.editable);
			QVERIFY(pending.errors == 0 && pending.files == 0 && pending == initial);
		}

		QVERIFY(exits == 1 && busy == (takeover ? u"L-L-"_s : u"L-"_s) && !e.isBusy());
		QVERIFY(f.saved.isEmpty() && f.failed.size() == initial.failed && e.parseError().isEmpty());
		QVERIFY(!e.canUndoReset() && !e.canRedoReset() && e.resetReview().isEmpty());
		if(reset)
		{
			QVERIFY(!e.canEdit() && !e.isDirty() && e.files().isEmpty() && e.rawText() == "{}\n"_L1);
			QVERIFY(e.subscriptionChanges().isEmpty() && e.warnings().isEmpty() && e.errorText().isEmpty());
			QVERIFY(f.toast.isEmpty() && state() == afterAction);
			return;
		}
		if(edit || refused)
		{
			QVERIFY(e.isDirty() == edit && e.canEdit() == edit && e.selectedFile() == initial.file);
			QVERIFY(e.rawText() == (edit ? draft : initial.text) && files.isEmpty() && f.toast.isEmpty());
			auto expected = afterAction;
			expected.error = u"Configuration is stale or unavailable. Keep a copy of your draft and reload."_s;
			++expected.errors;
			QVERIFY(state() == expected);
			return;
		}

		QVERIFY(files.size() == 1 && edits.size() == 1 && raw.size() == 1 && errors.isEmpty());
		QVERIFY(e.revision() == initial.revision + 1 && e.draftSerial() == initial.serial + 1);
		QVERIFY(e.canEdit() && !e.isDirty() && e.errorText().isEmpty() && e.subscriptionChanges().isEmpty());
		QVERIFY(e.selectedFile() == (takeover ? cFile : bFile) && e.rawText() == (takeover ? cRaw : bRaw));
		QVERIFY(takeover ? e.warnings().isEmpty() : e.warnings() == marker);
		if(!takeover && (active || backup))
		{
			QCOMPARE(f.toast.size(), 1);
			QVERIFY(f.toast.first().at(0).toString() == "info"_L1);
		}
		else QVERIFY(f.toast.isEmpty());

		if(scenario == "locked-fresh"_L1)
		{
			QVERIFY(e.isSelectedFileSubscribed() && e.editStatus() == "ready"_L1 && e.setMode(u"json"_s));
			const auto count = f.fake.requests().size();
			e.setRawText(draft);
			QVERIFY(e.isDirty() && e.parseError().isEmpty());
			f.stub.m_scripts[f.file].savedChanges = QJsonArray{change(u"x"_s, u"new"_s)};
			e.save();
			QTRY_VERIFY(!e.isBusy());
			f.barrier();
			QVERIFY(!QTest::currentTestFailed() && f.fake.requests().size() == count + 2);
			const auto sent = f.fake.requests().at(count);
			const auto fence = f.fake.requests().last();
			QVERIFY(fence.value(u"op"_s) == read && !fence.contains(u"cwd"_s) && fence.value(u"file"_s) == f.file);
			QVERIFY(sent.value(u"id"_s) != fence.value(u"id"_s) && sent.value(u"cwd"_s).toString() == "/work"_L1);
			QVERIFY(f.calls(write) == 2 && sent.value(u"op"_s) == write && sent.value(u"file"_s) == f.file);
			QVERIFY(sent.value(u"expected_revision"_s) == cRevision && sent.value(u"content"_s) == draft);
			QVERIFY(!sent.contains(u"release_ids"_s) && f.saved.size() == 1 && f.failed.size() == initial.failed);
			QVERIFY(f.toast.size() == 1 && e.canEdit() && !e.isDirty() && !e.isBusy() && e.errorText().isEmpty());
		}
	}

	void restrictedReadIsNotLocal_data()
	{
		scenarios({"legacy", "damaged"});
	}

	void restrictedReadIsNotLocal()
	{
		QFETCH(QString, scenario);
		ResetFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeRaw = uR"({"x":1})"_s;
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_hideEdits = scenario == "legacy"_L1;
		f.script.status = u"damaged"_s;
		f.editor.open();
		QTRY_VERIFY(!f.editor.isBusy() && f.editor.isSelectedFileSubscribed());
		QVERIFY(!f.editor.canEdit() && f.editor.rawText() == f.stub.m_activeRaw);
		f.editor.resetOverrides({}, true);
		f.editor.setRawText(u"{}"_s);
		f.editor.save();
		f.barrier();
		QVERIFY(!f.editor.isBusy() && !f.editor.canEdit());
		QVERIFY(f.calls(u"save_config_file"_s) == 0 && f.calls(u"preview_config_reset"_s) == 0);
	}

	void saveRequiresFreshRead_data()
	{
		QTest::addColumn<QString>("reply");
		QTest::addColumn<bool>("unknown");
		QTest::addColumn<bool>("local");
		QTest::newRow("stale") << u"config_stale"_s << false << false;
		QTest::newRow("unavailable") << u"config_unavailable"_s << false << false;
		QTest::newRow("commit-unknown") << u"config_commit_unknown"_s << true << false;
		QTest::newRow("future-code") << u"config_future"_s << true << false;
		QTest::newRow("whitespace") << u" \t "_s << true << false;
		QTest::newRow("other-domain") << u"attachment_missing"_s << true << false;
		QTest::newRow("local-future-code") << u"config_future"_s << true << true;
		QTest::newRow("local-whitespace") << u" \t "_s << true << true;
		QTest::newRow("missing-ok") << u"missing"_s << true << false;
		QTest::newRow("array-result") << u"array"_s << true << false;
		QTest::newRow("string-ok") << u"string"_s << true << false;
		QTest::newRow("invalid-success") << u"malformed"_s << true << false;
		QTest::newRow("mismatched-selection") << u"mismatch"_s << true << false;
		QTest::newRow("disconnect") << u"disconnect"_s << true << false;
	}

	void saveRequiresFreshRead()
	{
		QFETCH(QString, reply);
		QFETCH(bool, unknown);
		QFETCH(bool, local);
		SaveRefusalFixture f;
		f.prepare(local);
		QSignalSpy reconnect(&f.connection, &workspace::Connection::connected);
		QList<QJsonObject> saves;
		int reads = 0;
		const auto answer = f.fake.onRequest;
		f.fake.onRequest = [&, answer](const QJsonObject& request) {
			if(request.value(u"op"_s).toString() == "get_config_files"_L1)
			{
				++reads;
			}
			if(request.value(u"op"_s).toString() != "save_config_file"_L1)
			{
				answer(request);
				return;
			}
			saves.append(request);
			if(reply == "disconnect"_L1)
			{
				f.fake.socket()->close();
			}
			else if(reply == "missing"_L1)
			{
				f.fake.send({{u"kind"_s, u"response"_s}, {u"id"_s, request.value(u"id"_s)}, {u"error"_s, u"do-not-echo"_s}});
			}
			else if(reply == "array"_L1 || reply == "string"_L1)
			{
				QJsonObject frame{{u"kind"_s, u"response"_s}, {u"id"_s, request.value(u"id"_s)}, {u"ok"_s, true}};
				if(reply == "array"_L1)
				{
					frame.insert(u"result"_s, QJsonArray{});
				}
				else
				{
					frame.insert(u"ok"_s, u"true"_s);
				}
				f.fake.send(frame);
			}
			else if(reply == "malformed"_L1)
			{
				f.fake.respond(request, {});
			}
			else if(reply == "mismatch"_L1)
			{
				f.stub.m_activeCopies = 2;
				answer(request);
				f.stub.m_activeCopies = 1;
			}
			else
			{
				f.fake.fail(request, u"do-not-echo"_s, reply);
			}
		};
		f.editor.save();
		QTRY_COMPARE(saves.size(), 1);
		QTRY_COMPARE(f.failed.count(), 1);
		f.checkWrite(saves.first(), f.draft);
		f.checkRefusal();
		QVERIFY(!f.editor.canEdit());
		QVERIFY(f.editor.errorText() == (unknown ? u"Save outcome unknown. Keep a copy and reload before retrying."_s
		                                        : u"Configuration is stale or unavailable. Keep a copy of your draft and reload."_s));
		f.editor.save();
		QVERIFY(!f.editor.isBusy());
		QCOMPARE(f.failed.size(), 2); // The second attempt fails locally.
		QCOMPARE(saves.size(), 1);
		if(reply == "disconnect"_L1)
		{
			QTRY_VERIFY(!reconnect.isEmpty());
		}
		QVERIFY(f.connection.isConnected());
		QVERIFY(!f.editor.canEdit());
		f.editor.discard();
		QVERIFY(!f.editor.canEdit() && !f.editor.isDirty());
		QCOMPARE(reads, 0);
		f.stub.m_rejectLoad = true;
		f.editor.reloadFromDisk();
		QTRY_VERIFY(!f.editor.isBusy());
		QCOMPARE(reads, 1);
		QVERIFY(!f.editor.canEdit() && !f.editor.errorText().isEmpty());
		f.stub.m_rejectLoad = false;
		f.editor.reloadFromDisk();
		QTRY_VERIFY(f.editor.canEdit() && !f.editor.isBusy());
		QVERIFY(f.editor.rawText() == f.stub.m_activeRaw && f.editor.errorText().isEmpty() && !f.editor.isDirty());
		QCOMPARE(reads, 2);
		QCOMPARE(saves.size(), 1);
		QCOMPARE(f.failed.size(), 2);
		QVERIFY(f.saved.isEmpty() && f.toast.isEmpty());
	}

	void saveRefusalKeepsCorrection_data()
	{
		QTest::addColumn<QJsonObject>("fields");
		QTest::addColumn<QString>("message");
		QTest::addColumn<bool>("local");
		const auto rejected = u"The server rejected the save. Check your draft and try again."_s;
		const QJsonObject nullCode{{u"code"_s, QJsonValue::Null}};
		QTest::newRow("missing") << QJsonObject{} << rejected << false;
		QTest::newRow("null") << nullCode << rejected << false;
		QTest::newRow("local-missing") << QJsonObject{} << rejected << true;
		QTest::newRow("local-null") << nullCode << rejected << true;
		QTest::newRow("conflict") << QJsonObject{{u"code"_s, u"config_conflict"_s}}
		                          << u"Reset the conflicting changes together or reset all. Your draft has not been replaced."_s << false;
		QTest::newRow("trust") << QJsonObject{{u"code"_s, u"config_trust_required"_s}}
		                       << u"The destination changed. Review the source and create a separate subscription."_s << false;
		QTest::newRow("invalid-reset") << QJsonObject{{u"code"_s, u"invalid_reset"_s}}
		                               << u"This change cannot be reset separately. Check the draft or reset the entire block."_s << false;
	}

	void saveRefusalKeepsCorrection()
	{
		QFETCH(QJsonObject, fields);
		QFETCH(QString, message);
		QFETCH(bool, local);
		SaveRefusalFixture f;
		f.prepare(local);
		const auto count = f.fake.requests().size();
		const auto answer = f.fake.onRequest;
		f.fake.onRequest = [&](const QJsonObject& request) {
			fields.insert(u"kind"_s, u"response"_s);
			fields.insert(u"id"_s, request.value(u"id"_s));
			fields.insert(u"ok"_s, false);
			fields.insert(u"error"_s, u"do-not-echo"_s);
			f.fake.send(fields);
		};
		f.editor.save();
		QTRY_COMPARE(f.failed.size(), 1);
		QCOMPARE(f.fake.requests().size(), count + 1);
		f.checkWrite(f.fake.requests().last(), f.draft);
		f.checkRefusal();
		QVERIFY(f.editor.canEdit() && f.editor.errorText() == message);

		f.fake.onRequest = answer;
		f.script.savedChanges = QJsonArray{change(u"x"_s, u"new"_s)};
		const auto corrected = u"{\"x\":2}\n"_s;
		f.editor.setRawText(corrected);
		QCOMPARE(f.fake.requests().size(), count + 1);
		QVERIFY(f.editor.canEdit() && f.editor.isDirty() && !f.editor.isBusy());
		f.editor.save();
		QTRY_COMPARE(f.saved.size() + f.failed.size(), 2);
		QCOMPARE(f.saved.size(), 1);
		QCOMPARE(f.fake.requests().size(), count + 2);
		f.checkWrite(f.fake.requests().last(), corrected);
		QCOMPARE(f.failed.size(), 1);
		QCOMPARE(f.toast.size(), 1);
		QVERIFY(f.editor.canEdit() && !f.editor.isDirty() && !f.editor.isBusy());
		QVERIFY(f.editor.rawText() == corrected && f.editor.errorText().isEmpty());
		QVERIFY(!f.editor.canUndoReset() && !f.editor.canRedoReset());
	}

	void exactNumbersAcrossResetAndUndo()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org"_s}};
		f.stub.m_activeRaw = uR"({"a":9,"n":0.10000000000000001})"_s;
		auto& script = f.stub.m_scripts[u"ref.json"_s];
		script.changes = {change(u"a"_s, u"pin-a"_s)};
		script.previewChanges = {change(u"n"_s)};
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		QCOMPARE(f.editor.mode(), u"json"_s);
		const auto draft = uR"({"a":9,"n":0.1})"_s;
		f.editor.setRawText(draft);
		const auto n = [&] { return f.editor.resetGroup({u"n"_s}).value(u"available"_s).toBool(); };
		QVERIFY(n());
		script.preview = uR"({"a":1,"n":0.1,"\u006e":1})"_s;
		f.editor.resetOverrides(f.editor.resetGroup({u"a"_s}), false);
		QTRY_VERIFY(!f.editor.isBusy());
		QCOMPARE(f.editor.rawText(), draft);
		QVERIFY(!f.editor.canUndoReset());
		script.preview = uR"({"a":1,"n":0.1})"_s;
		f.editor.resetOverrides(f.editor.resetGroup({u"a"_s}), false);
		QTRY_VERIFY(f.editor.canUndoReset());
		QVERIFY(n());
		const auto equivalent = uR"({"a":1,"n":10000000000000001e-17})"_s;
		f.editor.setRawText(equivalent);
		QVERIFY(!n());
		f.editor.undoReset(false);
		QVERIFY(n());
		f.editor.undoReset(false);
		QCOMPARE(f.editor.rawText(), draft);
		QVERIFY(n());
		f.editor.undoReset(true);
		f.editor.undoReset(true);
		QCOMPARE(f.editor.rawText(), equivalent);
		QVERIFY(!n());
		f.editor.save();
		QTRY_VERIFY(!f.editor.isDirty());
		const auto request = f.stub.m_requests.last();
		QCOMPARE(request.value(u"content"_s).toString(), equivalent);
		QCOMPARE(request.value(u"release_ids"_s).toArray(), QJsonArray{u"pin-a"_s});
	}

	void numericRuntimeResetPaths()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org"_s}};
		f.stub.m_activeRaw = uR"({"n":1.00e3,"provider":{"p":{"options":{"chunkTimeout":1000.0},"models":{"m":{"limit":{"context":1000.0}}}}},"delay":{"bash":0.10000000000000001},"list":[0.10000000000000001]})"_s;
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		const auto raw = uR"({"n":1000,"provider":{"p":{"options":{"chunkTimeout":1000},"models":{"m":{"limit":{"context":1000}}}}},"delay":{"bash":0.1},"list":[0.1]})"_s;
		f.editor.setRawText(raw);
		QCOMPARE(f.editor.subscriptionChanges().size(), 4);
		QVERIFY(!f.editor.resetGroup({u"n"_s}).value(u"modified"_s).toBool());
		const QStringList options{u"provider"_s, u"p"_s, u"options"_s, u"chunkTimeout"_s};
		const QStringList limit{u"provider"_s, u"p"_s, u"models"_s, u"m"_s, u"limit"_s, u"context"_s};
		for(const auto& path : {options, limit, QStringList{u"delay"_s}, QStringList{u"list"_s}})
		{
			const auto target = f.editor.resetTarget({QVariant(path)});
			QCOMPARE(target.value(u"draftPaths"_s).toList(), QVariantList{QVariant(path)});
		}
		f.stub.m_scripts[u"ref.json"_s].preview = f.stub.m_activeRaw;
		f.editor.resetOverrides(f.editor.resetTarget({QVariant(options), QVariant(limit), QVariant(QStringList{u"delay"_s}),
		                                               QVariant(QStringList{u"list"_s})}), false);
		QTRY_VERIFY(f.editor.canUndoReset());
		const auto request = f.stub.m_requests.last();
		QCOMPARE(request.value(u"content"_s).toString(), raw);
		const auto paths = request.value(u"target"_s).toObject().value(u"draft_paths"_s).toArray();
		QCOMPARE(paths.size(), 4);
		QVERIFY(paths.contains(QJsonArray::fromStringList(options)));
		QVERIFY(paths.contains(QJsonArray::fromStringList(limit)));
		QVERIFY(paths.contains(QJsonArray{u"delay"_s}));
		QVERIFY(paths.contains(QJsonArray{u"list"_s}));
	}

	void resetReleaseScope_data()
	{
		QTest::addColumn<QString>("scenario");
		QTest::addColumn<QString>("outcome");
		const auto row = [](const char* name, const QString& outcome) {
			QTest::newRow(name) << QString::fromLatin1(name) << outcome;
		};
		for(const auto* name : {"scalar", "array", "null", "rules", "mixed", "non-alias", "suffix", "over-count",
		                        "reverse-scalar", "reverse-two-groups", "unrelated", "missing-visible", "duplicate",
		                        "unknown", "missing-id", "wrong-path", "duplicate-path", "blocked-preview", "released-in-changes",
		                        "wrong-file", "wrong-revision", "duplicate-key", "array-frame", "incomplete-all"})
		{
			row(name, u"reject"_s);
		}
		for(const auto* name : {"explicit-hidden", "all", "blocked", "visible-group"})
		{
			row(name, u"direct"_s);
		}
		for(const auto* name : {"alias", "reverse", "reverse-suffix", "two-hidden", "parent", "triple"})
		{
			row(name, u"review"_s);
		}
	}

	void resetReleaseScope()
	{
		QFETCH(QString, scenario);
		QFETCH(QString, outcome);
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		const auto file = u"ref.json"_s;
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_activeRaw = uR"({"n":2,"obj":{},"array":[],"null":null,"scalar":2,"tools":{},"permission":{},"agent":{"a":{"can_spawn":true}},"mode":{"a":{"can_spawn":true}},"other":{"a":{"can_spawn":true}},"mcp":{"m":{"env":{"key":2}}},"provider":{"p":{"options":{"base_url":"test"}}}})"_s;
		auto pin = change(u"n"_s, u"N"_s);
		auto hidden = hiddenChange(u"H"_s);
		const auto agent = QJsonArray{u"agent"_s, u"a"_s, u"can_spawn"_s};
		const bool reverse = scenario.startsWith(u"reverse"_s);
		const bool all = scenario == "all"_L1 || scenario == "incomplete-all"_L1;
		if(scenario == "alias"_L1 || scenario == "over-count"_L1 || scenario == "reverse"_L1 || scenario == "reverse-two-groups"_L1)
		{
			pin.insert(u"path"_s, agent);
		}
		if(scenario == "non-alias"_L1)
		{
			pin.insert(u"path"_s, QJsonArray{u"other"_s, u"a"_s, u"can_spawn"_s});
		}
		if(scenario == "suffix"_L1 || scenario == "reverse-suffix"_L1)
		{
			pin.insert(u"path"_s, QJsonArray{u"mcp"_s, u"m"_s, u"env"_s, u"key"_s});
		}
		if(scenario == "triple"_L1)
		{
			pin.insert(u"path"_s, QJsonArray{u"provider"_s, u"p"_s, u"options"_s, u"base_url"_s});
		}
		if(scenario == "two-hidden"_L1)
		{
			pin = hiddenChange(u"N"_s);
		}
		if(scenario == "rules"_L1)
		{
			pin = change(u"tools"_s, u"N"_s);
		}
		if(scenario == "blocked"_L1)
		{
			pin.insert(u"blocked"_s, true);
			hidden.insert(u"blocked"_s, true);
			f.stub.m_scripts[file].status = u"conflict"_s;
		}
		QJsonArray marks{pin, hidden};
		QJsonArray release{u"N"_s, u"H"_s};
		QJsonArray changes;
		auto other = change(u"obj"_s, u"O"_s);
		if(scenario == "over-count"_L1 || scenario == "triple"_L1)
		{
			marks.append(hiddenChange(u"J"_s));
			release.append(u"J"_s);
		}
		if(scenario == "reverse-two-groups"_L1)
		{
			other.insert(u"path"_s, QJsonArray{u"mode"_s, u"a"_s, u"can_spawn"_s});
			marks.append(other);
			release.append(u"O"_s);
		}
		if(scenario == "mixed"_L1)
		{
			marks.append(change(u"permission"_s, u"P"_s));
			release.append(u"P"_s);
		}
		if(scenario == "unrelated"_L1 || scenario == "wrong-path"_L1)
		{
			marks.append(other);
			release = {u"N"_s};
			if(scenario == "unrelated"_L1)
			{
				release.append(u"O"_s);
			}
			else
			{
				changes.append(change(u"other"_s, u"O"_s));
			}
		}
		if(scenario == "missing-visible"_L1 || scenario == "visible-group"_L1)
		{
			pin.insert(u"path"_s, agent);
			other.insert(u"path"_s, QJsonArray{u"agent"_s, u"a"_s, u"spawn"_s});
			other.insert(u"kind"_s, u"removed"_s);
			marks = {pin, other};
			release = {u"N"_s};
			if(scenario == "visible-group"_L1)
			{
				release.append(u"O"_s);
			}
		}
		const bool draft = scenario == "scalar"_L1 || scenario == "parent"_L1 || scenario == "array"_L1 || scenario == "null"_L1;
		if(draft || scenario == "explicit-hidden"_L1 || scenario == "missing-id"_L1)
		{
			release = {u"H"_s};
		}
		if(scenario == "incomplete-all"_L1)
		{
			release = {u"N"_s};
		}
		if(scenario == "duplicate"_L1 || scenario == "unknown"_L1)
		{
			release = {u"N"_s, scenario == "duplicate"_L1 ? u"N"_s : u"unknown"_s};
		}
		if(scenario == "duplicate-path"_L1 || scenario == "blocked-preview"_L1 || scenario == "released-in-changes"_L1)
		{
			release = {u"N"_s};
			auto mark = change(u"draft"_s);
			mark.insert(u"blocked"_s, scenario == "blocked-preview"_L1);
			changes = {scenario == "released-in-changes"_L1 ? pin : mark};
			if(scenario == "duplicate-path"_L1)
			{
				changes.append(mark);
			}
		}
		f.stub.m_scripts[file].changes = marks;
		f.stub.m_scripts[file].previewRelease = release;
		f.stub.m_scripts[file].previewChanges = changes;
		f.stub.m_scripts[file].preview = scenario == "duplicate-key"_L1 ? uR"({"a":1,"\u0061":2})"_s : f.stub.m_activeRaw;
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		QVERIFY(f.editor.subscriptionChanges().size() >= 2);
		const int index = reverse || scenario == "explicit-hidden"_L1 ? 1 : 0;
		auto target = f.editor.subscriptionChanges().at(index).toMap().value(u"target"_s).toMap();
		if(draft)
		{
			const QStringList path{scenario == "parent"_L1 ? u"obj"_s : scenario};
			f.editor.setValueAt(path, 3);
			target = f.editor.resetGroup(path);
		}
		if(scenario == "mixed"_L1)
		{
			target.insert(u"ids"_s, QStringList{u"N"_s, u"P"_s});
		}
		if(scenario == "wrong-file"_L1 || scenario == "wrong-revision"_L1 || scenario == "array-frame"_L1)
		{
			const auto answer = f.fake.onRequest;
			f.fake.onRequest = [&, answer](const QJsonObject& request) {
				if(request.value(u"op"_s) != u"preview_config_reset"_s)
				{
					answer(request);
					return;
				}
				f.stub.m_requests.append(request);
				if(scenario == "array-frame"_L1)
				{
					f.fake.send({{u"kind"_s, u"response"_s}, {u"id"_s, request.value(u"id"_s)}, {u"ok"_s, true}, {u"result"_s, QJsonArray{}}});
					return;
				}
				f.fake.respond(request, {{u"file"_s, scenario == "wrong-file"_L1 ? u"other"_s : file},
				                         {u"revision"_s, scenario == "wrong-revision"_L1 ? u"other"_s : f.stub.revision(file)},
				                         {u"release_ids"_s, QJsonArray{u"N"_s}}, {u"changes"_s, QJsonArray{}}, {u"raw_text"_s, f.stub.m_activeRaw}});
			};
		}
		const auto before = f.editor.rawText();
		const auto serial = f.editor.draftSerial();
		const auto count = f.stub.m_requests.size();
		f.editor.resetOverrides(target, all);
		QTRY_COMPARE(f.stub.m_requests.size(), count + 1);
		QTRY_VERIFY(!f.editor.isLoading());
		QVERIFY(f.editor.canEdit());
		if(outcome == "direct"_L1)
		{
			QVERIFY(f.editor.canUndoReset() && !f.editor.isBusy());
			return;
		}
		QVERIFY(!f.editor.canUndoReset() && f.editor.rawText() == before);
		QCOMPARE(f.editor.draftSerial(), serial);
		const auto review = f.editor.resetReview();
		if(outcome == "reject"_L1)
		{
			QVERIFY(!f.editor.errorText().isEmpty() && review.isEmpty() && !f.editor.isBusy());
			return;
		}
		QCOMPARE(review.size(), 3);
		const int extras = scenario == "triple"_L1 ? 2 : 1;
		QCOMPARE(review.value(u"count"_s).toInt(), extras);
		QCOMPARE(review.value(u"hiddenCount"_s).toInt(), reverse ? 0 : extras);
		f.editor.resolveResetReview(review.value(u"ticket"_s).toString(), true);
		QVERIFY(f.editor.canUndoReset() && !f.editor.isBusy());
		f.editor.save();
		QTRY_VERIFY(!f.editor.isDirty());
		QVERIFY(f.stub.m_requests.last().value(u"release_ids"_s).toArray() == release);
	}

	void resetKeepsCumulativeAuthorization()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		const auto file = u"ref.json"_s;
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_activeRaw = uR"({"n":2,"x":{"a":2}})"_s;
		const auto n = change(u"n"_s, u"N"_s);
		const auto x = change(u"x"_s, u"X"_s);
		f.stub.m_scripts[file].changes = {hiddenChange(u"H"_s), n, x};
		f.stub.m_scripts[file].preview = f.stub.m_activeRaw;
		f.stub.m_scripts[file].previewChanges = {n, x};
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		QCOMPARE(f.editor.subscriptionChanges().size(), 3);
		const auto hidden = f.editor.subscriptionChanges().first().toMap().value(u"target"_s).toMap();
		f.editor.resetOverrides(hidden, false);
		QTRY_VERIFY(f.editor.canUndoReset());
		const auto count = f.stub.m_requests.size();
		f.editor.setValueAt({u"x"_s, u"a"_s}, 7);
		f.editor.setValueAt({u"x.a"_s}, 3);
		f.editor.resetOverrides(hidden, false);
		f.editor.resetOverrides({}, false);
		f.editor.resetOverrides({{u"ids"_s, QStringList{u"N"_s, u"N"_s}}}, false);
		const QVariant dotted = QStringList{u"x.a"_s};
		const QVariant child = QStringList{u"x"_s, u"a"_s};
		for(const auto& paths : {QVariantList{child}, QVariantList{dotted, dotted}, QVariantList{QVariant(QStringList{})}})
		{
			f.editor.resetOverrides({{u"draftPaths"_s, paths}}, false);
			QVERIFY(!f.editor.isBusy() && !f.editor.errorText().isEmpty());
		}
		const auto target = f.editor.resetGroup({u"n"_s});
		const auto before = f.editor.draftSerial();
		f.stub.m_scripts[file].previewRelease = QJsonArray{u"N"_s};
		f.stub.m_scripts[file].previewChanges = {x, change(u"x.a"_s)};
		f.stub.m_scripts[file].preview = uR"({"n":1,"x":{"a":7},"x.a":3})"_s;
		f.editor.resetOverrides(target, false);
		QTRY_COMPARE(f.stub.m_requests.size(), count + 1);
		QTRY_VERIFY(!f.editor.isBusy());
		QCOMPARE(f.editor.draftSerial(), before);
		QVERIFY(!f.editor.errorText().isEmpty());
		f.editor.resetOverrides(target, false);
		QTRY_VERIFY(!f.editor.isBusy());
		QVERIFY(f.editor.draftSerial() != before && f.editor.resetReview().isEmpty());
		f.editor.save();
		QTRY_VERIFY(!f.editor.isDirty());
		QVERIFY((f.stub.m_requests.last().value(u"release_ids"_s).toArray() == QJsonArray{u"H"_s, u"N"_s}));
	}

	void neutralPreviewUsesOnlyLiteralPutAncestors()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		const auto file = u"ref.json"_s;
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_activeRaw = uR"({"x":{},"y":9,"list":[1],"permission":{}})"_s;
		auto removed = change(u"retry"_s, u"R"_s);
		removed.insert(u"kind"_s, u"removed"_s);
		f.stub.m_scripts[file].changes = {change(u"x"_s, u"X"_s), change(u"y"_s, u"Y"_s), removed};
		f.stub.m_scripts[file].preview = uR"({"x":{},"y":1,"list":[1],"permission":{}})"_s;
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		QVERIFY(f.editor.setMode(u"json"_s));
		f.editor.resetOverrides(f.editor.resetGroup({u"y"_s}), false);
		QTRY_VERIFY(f.editor.canUndoReset());
		f.editor.setRawText(uR"({"x":{"":2},"xx":{"a":1},"y":1,"retry":{"max_delay":1},"list":[2],"permission":{"a":"ask"},"":2,"0":2,"/":1})"_s);
		QVERIFY(f.editor.resetGroup({u"x"_s}).value(u"ids"_s).toStringList() == QStringList{u"X"_s});
		const QList<QStringList> leaves{{u"xx"_s, u"a"_s}, {u"retry"_s, u"max_delay"_s}, {u"list"_s},
		                                {u"permission"_s}, {u""_s}, {u"0"_s}, {u"/"_s}};
		for(const auto& path : leaves)
		{
			const auto target = f.editor.resetTarget({QVariant(path)});
			QVERIFY(target.value(u"draftPaths"_s).toList() == QVariantList{QVariant(path)});
		}
		f.editor.setRawText(f.stub.m_scripts[file].preview);
		QVERIFY(f.editor.subscriptionChanges().isEmpty());
	}

	void previewFailureIsNotSave_data()
	{
		scenarios({"config_commit_unknown", "invalid_reset", "empty", "future", "success"});
	}

	void previewFailureIsNotSave()
	{
		QFETCH(QString, scenario);
		ResetFixture f;
		auto& e = f.editor;
		const auto x = change(u"x"_s, u"X"_s);
		const auto y = change(u"y"_s, u"Y"_s);
		f.load(uR"({"x":1,"y":2})"_s, {x, y});
		f.script.preview = e.rawText();
		f.script.previewChanges = {y};
		f.adopt(f.pick(u"X"_s), {u"X"_s});
		const auto target = f.pick(u"Y"_s);
		QVERIFY(target.value(u"available"_s).toBool());
		const auto draft = e.rawText();
		const auto marks = e.subscriptionChanges();
		const auto serial = e.draftSerial();
		const bool undo = e.canUndoReset(), redo = e.canRedoReset();
		const auto count = f.fake.requests().size();
		QSignalSpy replaced(&e, &Editor::draftReplaced);
		QSignalSpy saved(&e, &Editor::saved);
		QSignalSpy failed(&e, &Editor::saveFailed);
		QSignalSpy toast(&e, &Editor::toastRequested);
		const bool success = scenario == "success"_L1;
		const auto expected = scenario == "invalid_reset"_L1
		    ? u"This change cannot be reset separately. Check the draft or reset the entire block."_s
		    : u"Configuration is stale or unavailable. Keep a copy of your draft and reload."_s;
		bool unexpected = false;
		const auto observer = connect(&e, &Editor::errorTextChanged, this, [&] {
			unexpected |= !e.errorText().isEmpty() && e.errorText() != expected;
		});
		const auto answer = f.fake.onRequest;
		const auto restore = qScopeGuard([&] { disconnect(observer); f.fake.onRequest = answer; });
		f.fake.onRequest = [&](const QJsonObject& request) {
			if(request.value(u"op"_s).toString() != "preview_config_reset"_L1)
			{
				answer(request);
				return;
			}
			QJsonObject frame{{u"kind"_s, u"response"_s}, {u"id"_s, request.value(u"id"_s)}, {u"ok"_s, success}};
			if(success)
			{
				frame.insert(u"result"_s, QJsonObject{{u"file"_s, f.file}, {u"revision"_s, f.stub.revision(f.file)},
				             {u"raw_text"_s, draft}, {u"release_ids"_s, QJsonArray{u"X"_s, u"Y"_s}}, {u"changes"_s, QJsonArray{}}});
			}
			else
			{
				frame.insert(u"error"_s, u"preview-marker"_s);
				frame.insert(u"code"_s, scenario == "empty"_L1 ? u""_s : scenario);
			}
			f.fake.send(frame);
		};
		e.resetOverrides(target, false);
		QTRY_VERIFY(!e.isLoading() && f.fake.requests().size() == count + 1);
		f.fake.onRequest = answer;
		const auto request = f.fake.requests().last();
		QVERIFY(request.value(u"op"_s).toString() == "preview_config_reset"_L1);
		QVERIFY(request.value(u"release_ids"_s).toArray() == f.prior && request.value(u"content"_s).toString() == draft);
		QVERIFY(e.canEdit() && e.isDirty() && !e.isBusy() && e.resetReview().isEmpty());
		QVERIFY(saved.isEmpty() && failed.isEmpty() && toast.isEmpty() && f.calls(u"save_config_file"_s) == 0);
		QVERIFY(!unexpected && e.rawText() == draft);
		if(success)
		{
			QVERIFY(replaced.size() == 1 && e.errorText().isEmpty() && e.draftSerial() != serial);
			f.prior.append(u"Y"_s);
		}
		else
		{
			QVERIFY(replaced.isEmpty() && e.errorText() == expected && e.draftSerial() == serial);
			QVERIFY(e.subscriptionChanges() == marks && e.canUndoReset() == undo && e.canRedoReset() == redo);
		}
		f.saveDraft();
		QVERIFY(saved.size() == 1 && failed.isEmpty() && f.calls(u"save_config_file"_s) == 1);
		QVERIFY(f.fake.requests().last().value(u"release_ids"_s).toArray() == f.prior);
	}

	void resetReviewIsSingleUse()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		const auto file = u"ref.json"_s;
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org/"_s}};
		f.stub.m_activeRaw = uR"({"agent":{"a":{"can_spawn":true}}})"_s;
		auto pin = change({}, u"A"_s);
		pin.insert(u"path"_s, QJsonArray{u"agent"_s, u"a"_s, u"can_spawn"_s});
		f.stub.m_scripts[file].changes = {pin, hiddenChange(u"H"_s)};
		f.stub.m_scripts[file].preview = uR"({"agent":{"a":{"spawn":false}}})"_s;
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		const auto target = f.editor.resetGroup({u"agent"_s});
		const auto ticket = [&] { return f.editor.resetReview().value(u"ticket"_s).toString(); };
		const auto begin = [&] {
			f.stub.m_scripts[file].previewRelease = QJsonArray{u"A"_s, u"H"_s};
			f.editor.resetOverrides(target, false);
			QTRY_VERIFY(!ticket().isEmpty());
			QVERIFY(f.editor.isBusy() && !f.editor.isLoading() && !f.editor.isSaving());
		};
		QSignalSpy replaced(&f.editor, &workspace::ConfigEditorController::draftReplaced);
		begin();
		const auto first = ticket();
		const auto count = f.stub.m_requests.size();
		f.editor.save();
		f.editor.loadFile(f.stub.m_backupFile);
		f.editor.open();
		f.editor.resetOverrides({}, true);
		f.editor.resolveResetReview(first, false);
		QVERIFY(!f.editor.isBusy() && replaced.isEmpty());
		begin();
		QCOMPARE(f.stub.m_requests.size(), count + 1);
		const auto second = ticket();
		QVERIFY(first != second);
		f.editor.resolveResetReview(first, true);
		QVERIFY(ticket() == second && replaced.isEmpty());
		f.editor.resolveResetReview(second, true);
		f.editor.resolveResetReview(second, true);
		QCOMPARE(replaced.size(), 1);
		f.editor.undoReset(false);
		QVERIFY(f.editor.canRedoReset() && !f.editor.canUndoReset());
		begin();
		f.editor.resolveResetReview(ticket(), false);
		QVERIFY(f.editor.canRedoReset() && !f.editor.canUndoReset());
		begin();
		const auto stale = ticket();
		f.editor.setValueAt({u"other"_s}, 1);
		f.stub.m_scripts[file].preview = uR"({"agent":{"a":{"spawn":false}},"other":1})"_s;
		f.editor.resolveResetReview(stale, true);
		QVERIFY(!f.editor.isBusy() && f.editor.contains({u"other"_s}));
		begin();
		f.editor.discard();
		f.stub.m_scripts[file].preview = uR"({"agent":{"a":{"spawn":false}}})"_s;
		QVERIFY(!f.editor.isBusy() && !f.editor.isDirty());
		begin();
		QVERIFY(f.editor.setMode(u"json"_s));
		QVERIFY(!f.editor.isBusy() && ticket().isEmpty());
		begin();
		const auto disconnected = ticket();
		QSignalSpy connected(&f.connection, &workspace::Connection::connected);
		f.fake.socket()->close();
		QTRY_VERIFY(!connected.isEmpty());
		f.editor.resolveResetReview(disconnected, true);
		QVERIFY(!f.editor.isBusy() && !f.editor.canEdit());
		QCOMPARE(replaced.size(), 3); // Accepted, undone, discarded.
	}

	void configSubscriptionTargetsAndLatePreview()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org"_s}};
		f.stub.m_scripts[u"ref.json"_s].changes = QJsonArray{QJsonObject{{u"id"_s, u"saved"_s}, {u"path"_s, QJsonArray{}},
		                                          {u"kind"_s, u"removed"_s}, {u"blocked"_s, true}}};
		f.stub.m_activeRaw = u"{}"_s;
		f.editor.open();
		QTRY_VERIFY(f.editor.isSelectedFileSubscribed());
		QCOMPARE(f.editor.subscriptionChanges().size(), 1);
		const auto removed = f.editor.subscriptionChanges().first().toMap();
		QVERIFY(removed.value(u"path"_s).toStringList().isEmpty());
		QVERIFY(removed.value(u"blocked"_s).toBool());
		QVERIFY(f.editor.setMode(u"json"_s));
		f.editor.setRawText(uR"({"agent":{"a/b":{"spawn":false,"permission":{"*":"ask"}}},"list":[0]})"_s);
		const QStringList base{u"agent"_s, u"a/b"_s};
		const auto target = f.editor.resetTarget({QVariant(base + QStringList{u"can_spawn"_s}), QVariant(base + QStringList{u"spawn"_s})});
		QCOMPARE(target.value(u"draftPaths"_s).toList().size(), 1);
		QCOMPARE(target.value(u"draftPaths"_s).toList().first().toStringList(), base + QStringList{u"spawn"_s});
		QCOMPARE(f.editor.subscriptionChanges().size(), 4);
		QVERIFY(!f.editor.resetTarget({QVariant(base)}).value(u"available"_s).toBool());
		QVERIFY(f.editor.resetTarget({QVariant(base)}).value(u"modified"_s).toBool());
		QVERIFY(f.editor.resetTarget({QVariant(base + QStringList{u"permission"_s})}).value(u"available"_s).toBool());
		f.stub.m_scripts[u"ref.json"_s].preview = u"{\"next\":true}"_s;
		f.stub.m_holdPreview = true;
		f.editor.resetOverrides(removed.value(u"target"_s).toMap(), false);
		QTRY_VERIFY(f.stub.m_heldPreview);
		f.editor.setRawText(u"{\"late\":true}"_s);
		f.stub.releasePreview();
		QTRY_VERIFY(!f.editor.isBusy());
		QVERIFY(f.editor.contains({u"late"_s}));
		QVERIFY(!f.editor.canUndoReset());
		QVERIFY(!f.editor.errorText().isEmpty());
		f.editor.discard();
		QVERIFY(!f.editor.isDirty());
		QCOMPARE(f.editor.subscriptionChanges().size(), 1);
	}

	void configSubscriptionRequiresRevisionAndSafeVisual()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.stub.m_activeRaw = u"\uFEFF{\"n\":9007199254740993}"_s;
		f.stub.m_activeSubscription = QJsonObject{{u"url"_s, u"https://example.org"_s}};
		f.stub.m_hideEdits = true;
		f.editor.open();
		QTRY_VERIFY(f.editor.isSelectedFileSubscribed());
		QVERIFY(!f.editor.canEdit());
		QCOMPARE(f.editor.mode(), u"json"_s);
		QVERIFY(!f.editor.setMode(u"visual"_s));
		const auto count = f.stub.m_requests.size();
		f.editor.resetOverrides({}, true);
		f.editor.unlinkSubscription(f.editor.selectedFile());
		f.editor.deleteProfile(f.editor.selectedFile());
		f.editor.setRawText(u"{}"_s);
		f.editor.save();
		QVERIFY(!f.editor.isBusy());
		QCOMPARE(f.stub.m_requests.size(), count);
		f.editor.discard();
		f.stub.m_hideEdits = false;
		f.editor.open();
		QTRY_VERIFY(f.editor.canEdit());
		QVERIFY(!f.editor.safeVisualValue(uR"({"a":1,"\u0061":2})"_s));
		QVERIFY(!f.editor.safeVisualValue(u"0.1234567890123456789"_s));
		QVERIFY(f.editor.safeVisualValue(u"1.5"_s));
		f.editor.setRawText(u"{\"n\":9007199254740995}"_s);
		f.editor.save();
		QTRY_VERIFY(!f.editor.isBusy());
		QVERIFY(f.stub.m_activeRaw == u"{\"n\":9007199254740995}"_s);
	}

	void configSubscriptionBlocksObserverAndOldServer()
	{
		for(bool readonly : {false, true})
		{
			FakeBackend fake;
			fake.onHello = [&](const auto& hello) {
				fake.respondHello(hello, readonly ? proto::ProtocolVersion : proto::ProtocolVersion - 1, readonly);
			};
			workspace::Connection connection{Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s};
			workspace::BackendConfig config{connection};
			workspace::ConfigEditorController editor{connection, config};
			connection.start();
			QTRY_VERIFY(connection.isConnected());
			QVERIFY(!editor.writable());
			editor.open();
			editor.save();
			editor.resetOverrides({}, true);
			QVERIFY(!editor.isBusy());
		}
	}

	void subscriptionLifecyclePreservesEditsUntilUnlink()
	{
		EditorFixture f;
		QTRY_VERIFY(f.connection.isConnected());
		f.editor.open(u"/work"_s);
		QTRY_VERIFY(!f.editor.isLoading());
		QVERIFY(!f.editor.isSelectedFileSubscribed());
		QVERIFY(!f.editor.isSelectedFileExternal());

		QSignalSpy toastSpy(&f.editor, &workspace::ConfigEditorController::toastRequested);
		QSignalSpy savedSpy(&f.editor, &workspace::ConfigEditorController::saved);

		// Validation rejects invalid URL and too-small interval without sending a request.
		const qsizetype reqCountBefore = f.stub.m_requests.size();
		f.editor.createSubscriptionProfile(u"ftp://bad.example/ref.json"_s, u"Bad"_s, u"bad.json"_s, true, 60, true);
		QVERIFY(!f.editor.errorText().isEmpty());
		f.editor.createSubscriptionProfile(u"https://example.com/team.json"_s, u"Bad"_s, u"bad.json"_s, true, 2, true);
		QVERIFY(!f.editor.errorText().isEmpty());
		QCOMPARE(f.stub.m_requests.size(), reqCountBefore);

		// Create a subscribed profile.
		toastSpy.clear();
		f.editor.createSubscriptionProfile(u"https://example.com/team.json"_s, u"Team"_s, u"team.json"_s, true, 30, true);
		QTRY_COMPARE(f.editor.selectedFile(), u"team.json"_s);
		QVERIFY(!f.editor.isSelectedFileActive());
		QVERIFY(f.editor.isSelectedFileSubscribed());
		QCOMPARE(f.editor.selectedSubscription().value(u"url"_s).toString(), u"https://example.com/team.json"_s);
		QCOMPARE(f.editor.selectedSubscription().value(u"intervalMinutes"_s).toInt(), 30);
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Created subscription profile team.json"_s);

		// Reloading an inactive subscribed profile calls refresh_config_subscription (not reload_config).
		toastSpy.clear();
		f.editor.reloadFromDisk();
		QTRY_COMPARE(f.stub.m_refreshCalls, 1);
		QCOMPARE(f.stub.m_lastRefreshedFile, u"team.json"_s);
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Refreshed subscription team.json"_s);
		for(const QJsonObject& req : std::as_const(f.stub.m_requests))
		{
			QVERIFY(req.value(u"op"_s).toString() != u"reload_config"_s);
		}

		// Saving local edits preserves the subscription.
		const auto beforeSave = f.stub.revision(u"team.json"_s);
		f.stub.m_scripts[u"team.json"_s].savedChanges = QJsonArray{change(u"default_agent"_s, u"agent-pin"_s)};
		toastSpy.clear();
		f.editor.setStringAt({u"default_agent"_s}, u"plan"_s);
		f.editor.save();
		QTRY_COMPARE(savedSpy.count(), 1);
		QVERIFY(f.editor.isSelectedFileSubscribed());
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(f.stub.m_requests.last().value(u"expected_revision"_s).toString(), beforeSave);
		QCOMPARE(f.editor.subscriptionChanges().size(), 1);

		// Re-subscribe and unlink while keeping local file.
		toastSpy.clear();
		f.editor.saveSubscription(u"team.json"_s, u"https://example.com/team-v2.json"_s, u"Team v2"_s, false, 60, false);
		QTRY_VERIFY(!f.editor.isBusy());
		QVERIFY(!f.editor.errorText().isEmpty());
		QVERIFY(toastSpy.isEmpty());
		QCOMPARE(f.editor.selectedSubscription().value(u"url"_s).toString(), u"https://example.com/team.json"_s);
		f.editor.saveSubscription(u"team.json"_s, u"https://example.com/team.json"_s, u"Team v2"_s, false, 60, false);
		QTRY_VERIFY(!f.editor.isBusy());
		QCOMPARE(f.editor.subscriptionChanges().size(), 1);
		QCOMPARE(f.editor.selectedSubscription().value(u"autoUpdate"_s).toBool(), false);
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Subscription updated"_s);

		toastSpy.clear();
		f.editor.unlinkSubscription(u"team.json"_s);
		QTRY_VERIFY(!f.editor.isSelectedFileSubscribed());
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Detached from remote subscription — local file kept"_s);

		f.editor.saveSubscription(u"team.json"_s, u"https://example.com/team-v2.json"_s, u"Team v2"_s, false, 60, false);
		QTRY_COMPARE(f.editor.selectedSubscription().value(u"url"_s).toString(), u"https://example.com/team-v2.json"_s);
		QVERIFY(f.editor.subscriptionChanges().isEmpty());
		f.stub.m_scripts[u"team.json"_s].status = u"conflict"_s;
		f.editor.saveSubscription(u"team.json"_s, u"https://example.com/team-v3.json"_s, u"Team v3"_s, false, 60, false);
		QTRY_VERIFY(!f.editor.isBusy());
		QVERIFY(!f.editor.errorText().isEmpty());
		QCOMPARE(f.editor.selectedSubscription().value(u"url"_s).toString(), u"https://example.com/team-v2.json"_s);
		f.editor.unlinkSubscription(u"team.json"_s);
		QTRY_VERIFY(!f.editor.isSelectedFileSubscribed());

		// External profile deletion emits removal message.
		f.stub.m_backupFile = u"/opt/external/ref.json"_s;
		f.stub.m_backupExternal = true;
		f.stub.m_hasBackup = true;
		f.editor.loadFile(u"/opt/external/ref.json"_s);
		QTRY_VERIFY(f.editor.isSelectedFileExternal());
		toastSpy.clear();
		f.editor.deleteProfile(u"/opt/external/ref.json"_s);
		QTRY_COMPARE(f.editor.files().size(), 1);
		QTRY_COMPARE(toastSpy.count(), 1);
		QCOMPARE(toastSpy.last().at(1).toString(), u"Removed reference to /opt/external/ref.json"_s);
	}
};

QTEST_GUILESS_MAIN(TestConfigEditor)
#include "tst_config_editor.moc"
