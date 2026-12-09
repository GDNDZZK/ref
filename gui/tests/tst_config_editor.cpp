#include "workspace/config_editor_controller.h"

#include "coro_test.h"
#include "fake_backend.h"

#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QSignalSpy>
#include <QtTest>
#include <memory>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;
using namespace refgui;
using namespace refgui::test;
using refgui::client::Backend;

namespace
{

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
	bool m_hasBackup = true;
	bool m_activeExists = true;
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
		QJsonArray files;
		files.append(QJsonObject{
			{u"file"_s, u"ref.json"_s},
			{u"active"_s, true},
			{u"exists"_s, m_activeExists},
			{u"label"_s, m_activeExists ? labelOf(m_activeRaw) : QString()},
			{u"summary"_s, u"1 provider · anthropic/claude-sonnet-4"_s},
			{u"modified_at"_s, 1760000060000LL},
			{u"size"_s, m_activeRaw.size()},
		});
		if(m_hasBackup)
		{
			files.append(QJsonObject{
				{u"file"_s, u"ref.json.1.bak"_s},
				{u"active"_s, false},
				{u"exists"_s, true},
				{u"label"_s, labelOf(m_backupRaw)},
				{u"summary"_s, u"openai/gpt-5"_s},
				{u"modified_at"_s, 1760000000000LL},
				{u"size"_s, m_backupRaw.size()},
			});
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
			if(file != u"ref.json"_s && !(file == u"ref.json.1.bak"_s && m_hasBackup))
			{
				m_fake.fail(request, u"Configuration file not found"_s, u"not_found"_s);
				return;
			}
			m_fake.respond(request, buildFilesResponse(file));
		}
		else if(op == u"save_config_file"_s)
		{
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
				m_backupRaw = createdRaw;
				m_hasBackup = true;
				selected = u"ref.json.1.bak"_s;
			}
			else
			{
				m_activeRaw = createdRaw;
				m_activeExists = true;
				selected = u"ref.json"_s;
			}
			m_fake.respond(request, buildFilesResponse(selected));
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
			else if(file == u"ref.json.1.bak"_s)
			{
				m_hasBackup = false;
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

} // namespace

class TestConfigEditor : public QObject
{
	Q_OBJECT

private slots:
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
		QCOMPARE(toastSpy.last().at(1).toString(), u"Configuration reloaded"_s);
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
};

QTEST_GUILESS_MAIN(TestConfigEditor)
#include "tst_config_editor.moc"
