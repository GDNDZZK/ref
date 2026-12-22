// The input box of a session against a fake backend: what it sends and how it follows the answers.
#include "client/backend.h"
#include "compose/prompt_history.h"
#include "composer/composer_model.h"
#include "composer/attachment_model.h"
#include "coro_test.h"
#include "workspace/session_directory.h"
#include "fake_backend.h"

#include <QBuffer>
#include <QClipboard>
#include <QCoreApplication>
#include <QGuiApplication>
#include <QFileInfo>
#include <QImage>
#include <QJsonArray>
#include <QMimeData>
#include <QScopeGuard>
#include <QSignalSpy>
#include <QTemporaryDir>
#include <QTranslator>
#include <QtTest>

#include <memory>

using namespace Qt::StringLiterals;
using namespace refgui;
using namespace refgui::test;
using refgui::client::Backend;
using refgui::composer::ComposerModel;
using refgui::session::SessionController;

namespace
{

constexpr int SettleMs = 100;       // time for the messages in flight to be handled
constexpr int SearchSettleMs = 200; // well past ComposerModel::FileSearchDelay and the answer

QJsonObject infoJson()
{
	return sessionInfoJson(u"ses_1"_s,
	                       {.name = u"one"_s,
	                        .title = u"A title"_s,
	                        .agent = u"plan"_s,
	                        .model = QJsonObject{{u"provider"_s, u"p"_s}, {u"model"_s, u"m"_s}, {u"variant"_s, u"high"_s}},
	                        .attached = 1});
}

QJsonObject configJson()
{
	const QJsonObject model{{u"provider"_s, u"p"_s}, {u"model"_s, u"m"_s}};
	return {{u"config"_s,
	         QJsonObject{{u"agents"_s,
	                      QJsonArray{QJsonObject{{u"name"_s, u"build"_s}, {u"description"_s, u"Builds"_s}},
	                                 QJsonObject{{u"name"_s, u"plan"_s}, {u"description"_s, u"Plans"_s}, {u"color"_s, u"#112233"_s}}}},
	                     {u"default_agent"_s, u"build"_s},
	                     {u"models"_s,
	                      QJsonArray{QJsonObject{{u"provider"_s, u"p"_s},
	                                             {u"provider_name"_s, u"Provider"_s},
	                                             {u"id"_s, u"m"_s},
	                                             {u"name"_s, u"Model M"_s},
	                                             {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}}}},
	                     {u"commands"_s, QJsonArray()}}}};
}

QJsonObject queuedMessage(const QString& id, const QString& text)
{
	return {{u"id"_s, id},
	        {u"role"_s, u"user"_s},
	        {u"time"_s, 1},
	        {u"source"_s, QJsonObject{{u"kind"_s, u"human"_s}}},
	        {u"parts"_s, QJsonArray{QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, text}, {u"time"_s, 1}}}}};
}

struct Fixture
{
	explicit Fixture(QJsonObject customConfig = configJson())
		: configReply(std::move(customConfig))
		, connection(Backend::Source(Backend::Mode::Remote{{fake.url(), u"token"_s}}), u"/work"_s)
		, backend(connection.backend())
		, config(connection)
		, controller(backend)
		, directory(connection)
		, composer(config, controller, history)
	{
		fake.onRequest = [this](const QJsonObject& request) { answer(request); };
		composer.setSessionDirectory(&directory);
		backend.start();
		QTRY_COMPARE(backend.state(), Backend::State::Connected);
		attach();
	}

	~Fixture()
	{
		backend.shutdown();
	}

	void attach()
	{
		QVERIFY(await(controller.attach(u"ses_1"_s)));
		QTRY_COMPARE(composer.modelName(), u"p/Model M"_s); // the configuration arrived
	}

	void answer(const QJsonObject& request)
	{
		const QString op = request.value(u"op"_s).toString();
		if(op == u"attach"_s)
		{
			QJsonObject snapshot{{u"info"_s, infoJson()}, {u"messages"_s, QJsonArray()}, {u"more_before"_s, false}};
			fake.respond(request, {{u"snapshot"_s, snapshot}});
		}
		else if(op == u"get_config"_s)
		{
			fake.respond(request, configReply);
		}
		else if(op == u"prompt"_s)
		{
			if(promptError.isEmpty())
			{
				fake.respond(request, {{u"queued"_s, false}, {u"message_id"_s, u"u1"_s}});
			}
			else
			{
				fake.fail(request, promptError);
			}
		}
		else if(op == u"shell"_s)
		{
			if(shellError.isEmpty())
			{
				fake.respond(request, {});
			}
			else
			{
				fake.fail(request, shellError);
			}
		}
		else if(op == u"list_files"_s && !filesError.isEmpty())
		{
			fake.fail(request, filesError);
		}
		else if(op == u"list_files"_s)
		{
			fake.respond(request, {{u"files"_s, QJsonArray::fromStringList(files)}});
		}
		else if(op == u"list_dirs"_s)
		{
			const QString reqPath = request.value(u"path"_s).toString();
			if(!dirsError.isEmpty())
			{
				fake.fail(request, dirsError, u"dir_not_found"_s);
			}
			else if(dirMap.contains(reqPath))
			{
				fake.respond(request, dirMap.value(reqPath));
			}
			else
			{
				fake.respond(request, {{u"path"_s, u"/work"_s}, {u"dirs"_s, QJsonArray::fromStringList(dirs)}, {u"files"_s, QJsonArray::fromStringList(dirFiles)}});
			}
		}
		else if(op == u"list_binaries"_s)
		{
			fake.respond(request, {{u"binaries"_s, QJsonArray::fromStringList(binaries)}});
		}
		else if(op == u"complete_shell"_s)
		{
			if(shellArgResponder)
			{
				fake.respond(request, {{u"items"_s, shellArgResponder(request)}});
			}
			else
			{
				fake.respond(request, {{u"items"_s, shellArgMap.value(request.value(u"line"_s).toString())}});
			}
		}
		else if(op == u"list_sessions"_s)
		{
			fake.respond(request, {{u"sessions"_s, liveSessions}});
		}
		else if(op == u"list_history"_s)
		{
			fake.respond(request, {{u"sessions"_s, historySessions}});
		}
		else if(op == u"expand_command"_s)
		{
			if(!expandError.isEmpty())
			{
				fake.fail(request, expandError);
			}
			else
			{
				const QString name = request.value(u"name"_s).toString();
				const QString args = request.value(u"args"_s).toString();
				const QString text = expandMap.contains(name) ? expandMap.value(name) : expansion.value_or(u"expanded "_s + args);
				fake.respond(request, {{u"text"_s, text}});
			}
		}
		else if(op == u"remove_queued"_s)
		{
			fake.respond(request, removal);
		}
		else
		{
			fake.respond(request, {});
		}
	}

	QList<QJsonObject> requestsOf(const QString& op) const
	{
		QList<QJsonObject> result;
		for(const QJsonObject& request : fake.requests())
		{
			if(request.value(u"op"_s).toString() == op)
			{
				result.append(request);
			}
		}
		return result;
	}

	// The server announces the prompts waiting.
	void queue(const QJsonArray& messages)
	{
		fake.send({{u"kind"_s, u"event"_s},
		           {u"session_id"_s, u"ses_1"_s},
		           {u"event"_s, QJsonObject{{u"type"_s, u"queue"_s}, {u"messages"_s, messages}}}});
	}

	// Types `text` the way the text area reports it.
	void type(const QString& text)
	{
		composer.edit(text, static_cast<int>(text.size()));
	}

	FakeBackend fake;
	QJsonObject configReply;
	workspace::Connection connection;
	Backend& backend;
	workspace::BackendConfig config;
	SessionController controller;
	workspace::SessionDirectory directory;
	compose::PromptHistory history;
	ComposerModel composer;
	QStringList files;
	QString filesError; // when set, list_files is refused with it
	QStringList dirs;
	QStringList dirFiles;
	QHash<QString, QJsonObject> dirMap;
	QString dirsError;
	QStringList binaries;
	QHash<QString, QJsonArray> shellArgMap;
	std::function<QJsonArray(const QJsonObject&)> shellArgResponder;
	QJsonArray liveSessions;
	QJsonArray historySessions;
	QString promptError;
	QString shellError;
	std::optional<QString> expansion;
	QHash<QString, QString> expandMap;
	QString expandError;
	QJsonObject removal;
};
} // namespace

class TestComposerModel : public QObject
{
	Q_OBJECT

private slots:
	void labelsFollowTheSessionAndTheConfiguration();
	void modelNameFormatsProviderPrefixAndBoundaries();
	void agentMissingFromTheConfigurationHasNoIndex();
	void sendsThePromptAndEmptiesTheDraft();
	void failedPromptComesBack();
	void bangStartsShellMode();
	void failedShellLineComesBackAsShellLine();
	void shellLineIsSentAsShell();
	void historyWalksBackAndForth();
	void historyKeepsShellLines();
	void mentionListFollowsTheQueryAndDropsStaleAnswers();
	void failedFileSearchEmptiesTheList();
	void acceptingAFileReplacesTheMention();
	void escapeClosesTheListFirst();
	void doubleEscapeInterrupts();
	void secondEscapeComesTooLate();
	void streamingDeltasDoNotDisarmInterrupt();
	void withdrawingFillsTheDraft();
	void withdrawingASentPromptTellsSo();
	void customCommandSendsTheExpandedText();
	void emptyExpansionSendsNothing();
	void imageFilesAreAttached();
	void clipboardImageIsAttached();
	void clipboardImagePathIsAttachedAndOtherTextIsLeftAlone();
	void clearDraftKeepsLongDraftsInTheHistory();
	void queueFollowsTheServer();
	void answersAfterTheModelIsGoneAreIgnored();
	void unknownSingleSlashTokenWarnsAndKeepsDraft();
	void slashArgumentCompletionsCoverPathsModelsAgentsVariantsAndSessions();
	void shellModeCompletionsAndHistoryFilterWork();
	void shellEscapeClipboardPipelinesDuplicateSessionsAndBackslashPathsWork();
	void atomicImagePlaceholderHelpersSyncDraftAndAttachments();
	void midTextSlashReplacementAndShellWrapperCompletionWork();
	void imageNumberingResetsPerDraft();
	void undoRedoSyncAttachmentsAndHistoryAvoidsTokenCollision();
	void undoRedoSyncShellModeCanPasteAndUserEdited();
	void shellArgCompleteShellTrailingSpaceCacheAndFallbackWork();
	void explicitCommandSpansBindSnapDeleteUndoAndExpandReliably();
	void attachmentModelExposesSizeAndLightboxItems();
	void completionChangedEmitsOnceBeforeModelReset();
	void goalSlashCompletionsCoverSubcommandsFilesRemoveAndClear();
	void agentArgCompletionLocalizesBuiltinDefaultsAndKeepsOverrides();
};
void TestComposerModel::labelsFollowTheSessionAndTheConfiguration()
{
	Fixture f;
	QCOMPARE(f.composer.agentName(), u"plan"_s);
	QCOMPARE(f.composer.agentColor(), u"#112233"_s);
	QCOMPARE(f.composer.agentIndex(), 1);
	QCOMPARE(f.composer.modelName(), u"p/Model M"_s);
	QCOMPARE(f.composer.variant(), u"high"_s);
	QVERIFY(f.composer.variantAvailable());
	QVERIFY(f.composer.isReady());
}

void TestComposerModel::modelNameFormatsProviderPrefixAndBoundaries()
{
	Fixture f;
	auto sendModel = [&f](const QString& provider, const QString& modelId) {
		QJsonObject info = infoJson();
		info.insert(u"model"_s, QJsonObject{{u"provider"_s, provider}, {u"model"_s, modelId}});
		f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_1"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, info}}}});
	};

	sendModel({}, u"local-m"_s);
	QTRY_COMPARE(f.composer.modelName(), u"local-m"_s);

	sendModel(u"openrouter"_s, u"anthropic/claude-sonnet-4"_s);
	QTRY_COMPARE(f.composer.modelName(), u"openrouter/anthropic/claude-sonnet-4"_s);

	sendModel(u"p"_s, {});
	QTRY_COMPARE(f.composer.modelName(), QString());
}

void TestComposerModel::agentMissingFromTheConfigurationHasNoIndex()
{
	Fixture f;
	QJsonObject info = infoJson();
	info.insert(u"agent"_s, u"ghost"_s);

	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_1"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, info}}}});

	QTRY_COMPARE(f.composer.agentName(), u"ghost"_s);
	QCOMPARE(f.composer.agentIndex(), ComposerModel::NoAgentIndex);
	QCOMPARE(f.composer.agentColor(), QString());
}

void TestComposerModel::sendsThePromptAndEmptiesTheDraft()
{
	Fixture f;
	QSignalSpy sent(&f.composer, &ComposerModel::sent);
	f.type(u"Do it  "_s);
	QVERIFY(f.composer.hasContent());

	QVERIFY(f.composer.submit());

	QVERIFY(!f.composer.hasContent());
	QTRY_COMPARE(sent.count(), 1);
	const auto prompts = f.requestsOf(u"prompt"_s);
	QCOMPARE(prompts.size(), 1);
	QCOMPARE(prompts.first().value(u"text"_s).toString(), u"Do it"_s);
	QCOMPARE(prompts.first().value(u"session_id"_s).toString(), u"ses_1"_s);
	QCOMPARE(f.history.items(), (QStringList{u"Do it"_s}));
}

void TestComposerModel::failedPromptComesBack()
{
	Fixture f;
	f.promptError = u"no way"_s;
	QSignalSpy failed(&f.composer, &ComposerModel::failed);
	f.type(u"Do it"_s);

	QVERIFY(f.composer.submit());

	QTRY_COMPARE(failed.count(), 1);
	QCOMPARE(f.composer.text(), u"Do it"_s);
}

void TestComposerModel::bangStartsShellMode()
{
	Fixture f;
	f.type(u"!"_s);
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), QString());

	f.composer.leaveShell();
	QVERIFY(!f.composer.shellMode());

	f.type(u"a!"_s);
	QVERIFY(!f.composer.shellMode());
}

void TestComposerModel::failedShellLineComesBackAsShellLine()
{
	Fixture f;
	f.shellError = u"no shell"_s;
	QSignalSpy failed(&f.composer, &ComposerModel::failed);
	f.type(u"!"_s);
	f.type(u"ls -l"_s);

	QVERIFY(f.composer.submit());

	QTRY_COMPARE(failed.count(), 1);
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"ls -l"_s);
}

void TestComposerModel::shellLineIsSentAsShell()
{
	Fixture f;
	f.type(u"!"_s);
	f.type(u"ls -l"_s);

	QVERIFY(f.composer.submit());

	QTRY_COMPARE(f.requestsOf(u"shell"_s).size(), 1);
	QCOMPARE(f.requestsOf(u"shell"_s).first().value(u"command"_s).toString(), u"ls -l"_s);
	QVERIFY(!f.composer.shellMode());
	QCOMPARE(f.history.items(), (QStringList{u"!ls -l"_s}));
	QVERIFY(f.requestsOf(u"prompt"_s).isEmpty());
}

void TestComposerModel::historyWalksBackAndForth()
{
	Fixture f;
	f.history.push(u"first"_s);
	f.history.push(u"second"_s);
	f.type(u"draft"_s);

	// Up needs an empty text, the cursor at the start, or a walk under way.
	QVERIFY(!f.composer.historyPrevious());
	f.composer.edit(u"draft"_s, 0);
	QVERIFY(f.composer.historyPrevious());
	QCOMPARE(f.composer.text(), u"second"_s);
	QVERIFY(f.composer.historyPrevious());
	QCOMPARE(f.composer.text(), u"first"_s);
	QVERIFY(f.composer.historyNext());
	QCOMPARE(f.composer.text(), u"second"_s);
	QVERIFY(f.composer.historyNext());
	QCOMPARE(f.composer.text(), u"draft"_s);
	QVERIFY(!f.composer.historyNext());
}

void TestComposerModel::historyKeepsShellLines()
{
	Fixture f;
	f.history.push(u"!make"_s);
	QVERIFY(f.composer.historyPrevious());
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"make"_s);
	QVERIFY(f.composer.historyNext());
	QVERIFY(!f.composer.shellMode());
}

void TestComposerModel::mentionListFollowsTheQueryAndDropsStaleAnswers()
{
	Fixture f;
	f.files = {u"src/main.rs"_s, u"src/"_s};
	QCOMPARE(f.composer.completionKind(), u"none"_s);

	f.type(u"look at @sr"_s);

	QCOMPARE(f.composer.completionKind(), u"file"_s);
	QCOMPARE(f.composer.completionQuery(), u"sr"_s);
	QTRY_COMPARE(f.composer.files()->rowCount(), 2);
	const auto requests = f.requestsOf(u"list_files"_s);
	QCOMPARE(requests.size(), 1);
	QCOMPARE(requests.first().value(u"query"_s).toString(), u"sr"_s);
	QCOMPARE(requests.first().value(u"cwd"_s).toString(), u"/work"_s);
	QCOMPARE(f.composer.files()->index(1, 0).data(composer::FileModel::IsDirectoryRole).toBool(), true);
	QCOMPARE(f.composer.files()->index(0, 0).data(composer::FileModel::NameRole).toString(), u"main.rs"_s);

	// Typing on within the delay asks once; leaving the mention clears the list.
	f.type(u"look at @src"_s);
	f.type(u"look at @src/"_s);
	f.type(u"look at"_s);
	QCOMPARE(f.composer.completionKind(), u"none"_s);
	QCOMPARE(f.composer.files()->rowCount(), 0);
	QTest::qWait(SearchSettleMs);
	QCOMPARE(f.requestsOf(u"list_files"_s).size(), 1);
}

void TestComposerModel::failedFileSearchEmptiesTheList()
{
	Fixture f;
	f.files = {u"src/main.rs"_s};
	f.type(u"look at @sr"_s);
	QTRY_COMPARE(f.composer.files()->rowCount(), 1);

	f.filesError = u"no such directory"_s;
	QTest::ignoreMessage(QtWarningMsg, "file search failed: \"no such directory\"");
	f.type(u"look at @src"_s);

	QTRY_COMPARE(f.requestsOf(u"list_files"_s).size(), 2);
	QTRY_COMPARE(f.composer.files()->rowCount(), 0);
	QCOMPARE(f.composer.completionKind(), u"file"_s);
}

void TestComposerModel::acceptingAFileReplacesTheMention()
{
	Fixture f;
	f.files = {u"src/main.rs"_s};
	f.type(u"see @ma and more"_s);
	f.composer.edit(u"see @ma and more"_s, 7);
	QTRY_COMPARE(f.composer.files()->rowCount(), 1);

	f.composer.acceptFile(0);

	QCOMPARE(f.composer.text(), u"see @src/main.rs and more"_s);
	QCOMPARE(f.composer.cursor(), 17);
	QCOMPARE(f.composer.completionKind(), u"none"_s);
}

void TestComposerModel::escapeClosesTheListFirst()
{
	Fixture f;
	f.type(u"/he"_s);
	QCOMPARE(f.composer.completionKind(), u"command"_s);
	QVERIFY(f.composer.escape());
	QCOMPARE(f.composer.completionKind(), u"none"_s);
	f.type(u"/hel"_s);
	QCOMPARE(f.composer.completionKind(), u"command"_s); // the text changed

	f.composer.clearDraft();
	f.type(u"!"_s);
	f.type(u"ls"_s);
	QVERIFY(f.composer.shellMode());
	QVERIFY(f.composer.escape());
	QVERIFY(!f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"ls"_s); // Escape leaves shell mode while keeping draft text
	QVERIFY(!f.composer.escape()); // nothing running, nothing to do
}

void TestComposerModel::doubleEscapeInterrupts()
{
	Fixture f;
	QSignalSpy interrupts(&f.composer, &ComposerModel::interruptRequested);
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_1"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, [] {
		                                                           QJsonObject info = infoJson();
		                                                           info[u"status"_s] = QJsonObject{{u"state"_s, u"busy"_s}};
		                                                           return info;
	                                                           }()}}}});
	QTRY_VERIFY(f.controller.isTurnInProgress());

	QVERIFY(f.composer.escape());
	QVERIFY(f.composer.isInterruptArmed());
	QCOMPARE(interrupts.count(), 0);
	QVERIFY(f.composer.escape());
	QCOMPARE(interrupts.count(), 1);
	QVERIFY(!f.composer.isInterruptArmed());
}

void TestComposerModel::secondEscapeComesTooLate()
{
	Fixture f;
	f.composer.setInterruptWindow(30);
	QSignalSpy interrupts(&f.composer, &ComposerModel::interruptRequested);
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_1"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, [] {
		                                                           QJsonObject info = infoJson();
		                                                           info[u"status"_s] = QJsonObject{{u"state"_s, u"busy"_s}};
		                                                           return info;
	                                                           }()}}}});
	QTRY_VERIFY(f.controller.isTurnInProgress());

	QVERIFY(f.composer.escape());
	QTRY_VERIFY(!f.composer.isInterruptArmed());
	QVERIFY(f.composer.escape()); // arms again
	QCOMPARE(interrupts.count(), 0);
}

void TestComposerModel::streamingDeltasDoNotDisarmInterrupt()
{
	Fixture f;
	f.composer.setInterruptWindow(5000);
	QSignalSpy interrupts(&f.composer, &ComposerModel::interruptRequested);
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_1"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, [] {
		                                                           QJsonObject info = infoJson();
		                                                           info[u"status"_s] = QJsonObject{{u"state"_s, u"busy"_s}};
		                                                           return info;
	                                                           }()}}}});
	QTRY_VERIFY(f.controller.isTurnInProgress());

	QVERIFY(f.composer.escape());
	QVERIFY(f.composer.isInterruptArmed());
	QCOMPARE(interrupts.count(), 0);

	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_1"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"message"_s},
	                                      {u"message"_s, QJsonObject{{u"id"_s, u"a2"_s},
	                                                               {u"role"_s, u"assistant"_s},
	                                                               {u"time"_s, 1},
	                                                               {u"parts"_s, QJsonArray()}}}}}});
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_1"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"delta"_s},
	                                      {u"message_id"_s, u"a2"_s},
	                                      {u"index"_s, 0},
	                                      {u"delta"_s, QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"Hello "_s}}}}}});
	QTRY_VERIFY(f.controller.model().partText(u"a2"_s, 0) == u"Hello "_s);
	f.fake.send({{u"kind"_s, u"event"_s},
	             {u"session_id"_s, u"ses_1"_s},
	             {u"event"_s, QJsonObject{{u"type"_s, u"delta"_s},
	                                      {u"message_id"_s, u"a2"_s},
	                                      {u"index"_s, 0},
	                                      {u"delta"_s, QJsonObject{{u"type"_s, u"text"_s}, {u"text"_s, u"world"_s}}}}}});
	QTRY_VERIFY(f.controller.model().partText(u"a2"_s, 0) == u"Hello world"_s);

	QVERIFY(f.composer.isInterruptArmed());
	QCOMPARE(interrupts.count(), 0);
	QVERIFY(f.composer.escape());
	QCOMPARE(interrupts.count(), 1);
	QVERIFY(!f.composer.isInterruptArmed());
}

void TestComposerModel::withdrawingFillsTheDraft()
{
	Fixture f;
	f.queue({queuedMessage(u"q1"_s, u"first"_s)});
	f.removal = {{u"removed"_s, true}, {u"text"_s, u"first"_s}, {u"images"_s, QJsonArray()}};
	QTRY_COMPARE(f.composer.queue()->rowCount(), 1);

	f.composer.withdraw(0);

	QTRY_COMPARE(f.composer.text(), u"first"_s);
	QCOMPARE(f.requestsOf(u"remove_queued"_s).first().value(u"message_id"_s).toString(), u"q1"_s);
}

void TestComposerModel::withdrawingASentPromptTellsSo()
{
	Fixture f;
	f.queue({queuedMessage(u"q1"_s, u"first"_s)});
	f.removal = {{u"removed"_s, false}, {u"text"_s, u""_s}, {u"images"_s, QJsonArray()}};
	QSignalSpy toasts(&f.composer, &ComposerModel::toastRequested);
	QTRY_COMPARE(f.composer.queue()->rowCount(), 1);

	f.composer.withdraw(0);

	QTRY_COMPARE(toasts.count(), 1);
	QCOMPARE(f.composer.text(), QString());
	QCOMPARE(f.composer.queue()->index(0, 0).data(composer::QueueModel::RemovingRole).toBool(), false);
}

void TestComposerModel::customCommandSendsTheExpandedText()
{
	Fixture f;
	f.composer.runCustomCommand(u"review"_s, u"main.rs"_s);

	QTRY_COMPARE(f.requestsOf(u"prompt"_s).size(), 1);
	QCOMPARE(f.requestsOf(u"expand_command"_s).first().value(u"name"_s).toString(), u"review"_s);
	QCOMPARE(f.requestsOf(u"prompt"_s).first().value(u"text"_s).toString(), u"expanded main.rs"_s);
}

void TestComposerModel::emptyExpansionSendsNothing()
{
	Fixture f;
	f.expansion = u"  "_s;
	QSignalSpy toasts(&f.composer, &ComposerModel::toastRequested);

	f.composer.runCustomCommand(u"empty"_s, {});

	QTRY_COMPARE(toasts.count(), 1);
	QVERIFY(f.requestsOf(u"prompt"_s).isEmpty());
}

void TestComposerModel::imageFilesAreAttached()
{
	Fixture f;
	QTemporaryDir dir;
	QFile file(dir.filePath(u"shot.png"_s));
	QVERIFY(file.open(QIODevice::WriteOnly));
	file.write("abc");
	file.close();
	QFile notes(dir.filePath(u"notes.txt"_s));
	QVERIFY(notes.open(QIODevice::WriteOnly));
	notes.write("hello");
	notes.close();
	f.type(u"look: "_s);

	QSignalSpy toasts(&f.composer, &ComposerModel::toastRequested);
	const QList<QUrl> urls{QUrl::fromLocalFile(file.fileName()), QUrl::fromLocalFile(notes.fileName()), QUrl(u"file:///nowhere/readme.txt"_s)};
	QCOMPARE(f.composer.attachUrls(urls), 2);
	QCOMPARE(toasts.count(), 1); // missing local file emits a warning toast

	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QVERIFY(f.composer.text().contains(u"[Image 1]"_s));
	QVERIFY(f.composer.text().contains(notes.fileName()));
	QCOMPARE(f.composer.attachments()->index(0, 0).data(composer::AttachmentModel::NameRole).toString(), u"shot.png"_s);

	QVERIFY(f.composer.submit());
	QTRY_COMPARE(f.requestsOf(u"prompt"_s).size(), 1);
	const QJsonArray images = f.requestsOf(u"prompt"_s).first().value(u"images"_s).toArray();
	QCOMPARE(images.size(), 1);
	QCOMPARE(images.first().toObject().value(u"data"_s).toString(), u"YWJj"_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
}

void TestComposerModel::clipboardImageIsAttached()
{
	Fixture f;
	QImage image(4, 4, QImage::Format_RGB32);
	image.fill(Qt::red);
	QGuiApplication::clipboard()->setImage(image);

	QVERIFY(f.composer.pasteFromClipboard());

	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QVERIFY(f.composer.text().contains(u"[Image 1]"_s));
	QVERIFY(f.composer.attachments()->index(0, 0).data(composer::AttachmentModel::SourceRole).toString().startsWith(u"data:image/png;base64,"_s));
}

void TestComposerModel::clipboardImagePathIsAttachedAndOtherTextIsLeftAlone()
{
	Fixture f;
	QTemporaryDir dir;
	QFile file(dir.filePath(u"shot.png"_s));
	QVERIFY(file.open(QIODevice::WriteOnly));
	file.write("abc");
	file.close();

	QGuiApplication::clipboard()->setText(file.fileName());
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.attachments()->rowCount(), 1);

	QFile notes(dir.filePath(u"notes.txt"_s));
	QVERIFY(notes.open(QIODevice::WriteOnly));
	notes.write("hello");
	notes.close();
	auto* mime = new QMimeData;
	mime->setUrls({QUrl::fromLocalFile(notes.fileName())});
	QGuiApplication::clipboard()->setMimeData(mime);
	QVERIFY(f.composer.pasteFromClipboard());
	QVERIFY(f.composer.text().contains(notes.fileName()));
	QCOMPARE(f.composer.attachments()->rowCount(), 1);

	auto* webMime = new QMimeData;
	webMime->setUrls({QUrl(u"https://example.com"_s)});
	QGuiApplication::clipboard()->setMimeData(webMime);
	QVERIFY(!f.composer.pasteFromClipboard());

	QGuiApplication::clipboard()->setText(u"just words"_s);
	QVERIFY(!f.composer.pasteFromClipboard()); // the text area pastes it
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
}

void TestComposerModel::clearDraftKeepsLongDraftsInTheHistory()
{
	Fixture f;
	f.type(u"short"_s);
	f.composer.clearDraft();
	QVERIFY(f.history.items().isEmpty());

	f.type(u"a draft long enough to keep"_s);
	f.composer.clearDraft();
	QCOMPARE(f.history.items(), (QStringList{u"a draft long enough to keep"_s}));
	QVERIFY(!f.composer.hasContent());
}

void TestComposerModel::queueFollowsTheServer()
{
	Fixture f;
	QCOMPARE(f.composer.queue()->rowCount(), 0);
	f.queue({queuedMessage(u"q1"_s, u"later"_s)});

	QTRY_COMPARE(f.composer.queue()->rowCount(), 1);
	const QModelIndex row = f.composer.queue()->index(0, 0);
	QCOMPARE(row.data(composer::QueueModel::TextRole).toString(), u"later"_s);
	QVERIFY(row.data(composer::QueueModel::SenderIdRole).toString().isEmpty());
	QVERIFY(row.data(composer::QueueModel::SenderNameRole).toString().isEmpty());
	QVERIFY(row.data(composer::QueueModel::RemovableRole).toBool());

	const QHash<int, QByteArray> roles = f.composer.queue()->roleNames();
	QCOMPARE(roles.value(composer::QueueModel::SenderIdRole), QByteArray("senderId"));
	QCOMPARE(roles.value(composer::QueueModel::SenderNameRole), QByteArray("senderName"));

	QJsonObject peer = queuedMessage(u"q2"_s, u"from teammate"_s);
	peer[u"source"_s] = QJsonObject{{u"kind"_s, u"peer"_s},
	                                {u"from_id"_s, u"ses_peer"_s},
	                                {u"from_name"_s, u"worker"_s},
	                                {u"msg_id"_s, u"m1"_s}};
	f.queue({peer});
	QTRY_COMPARE(f.composer.queue()->index(0, 0).data(composer::QueueModel::IdRole).toString(), u"q2"_s);
	const QModelIndex peerRow = f.composer.queue()->index(0, 0);
	QCOMPARE(peerRow.data(composer::QueueModel::SenderRole).toString(), u"from worker"_s);
	QCOMPARE(peerRow.data(composer::QueueModel::SenderIdRole).toString(), u"ses_peer"_s);
	QCOMPARE(peerRow.data(composer::QueueModel::SenderNameRole).toString(), u"worker"_s);
	QVERIFY(!peerRow.data(composer::QueueModel::RemovableRole).toBool());

	QSignalSpy dataChangedSpy(f.composer.queue(), &QAbstractItemModel::dataChanged);
	QJsonObject renamedPeer = peer;
	renamedPeer[u"source"_s] = QJsonObject{{u"kind"_s, u"peer"_s},
	                                       {u"from_id"_s, u"ses_peer"_s},
	                                       {u"from_name"_s, u"worker-v2"_s},
	                                       {u"msg_id"_s, u"m1"_s}};
	f.queue({renamedPeer});
	QTRY_COMPARE(f.composer.queue()->index(0, 0).data(composer::QueueModel::SenderNameRole).toString(), u"worker-v2"_s);
	QCOMPARE(f.composer.queue()->index(0, 0).data(composer::QueueModel::SenderRole).toString(), u"from worker-v2"_s);
	QVERIFY(dataChangedSpy.count() >= 1);
}

// Every request the model makes is held back, the model is destroyed, and then the answers arrive.
// The test passes without a sanitizer too; an address sanitizer build reports the access to the freed model.
void TestComposerModel::answersAfterTheModelIsGoneAreIgnored()
{
	Fixture f;
	const QStringList held{u"prompt"_s, u"shell"_s, u"expand_command"_s, u"list_files"_s, u"remove_queued"_s};
	QList<QJsonObject> pending;
	f.fake.onRequest = [&](const QJsonObject& request) {
		if(held.contains(request.value(u"op"_s).toString()))
		{
			pending.append(request);
			return;
		}
		f.answer(request);
	};
	f.queue({queuedMessage(u"q1"_s, u"first"_s)});
	auto gone = std::make_unique<ComposerModel>(f.config, f.controller, f.history);
	QTRY_COMPARE(gone->queue()->rowCount(), 1);
	gone->edit(u"look at @sr"_s, 11);
	QTRY_COMPARE(pending.size(), 1); // the file lookup waits a moment before it asks
	gone->edit(u"Do it"_s, 5);
	QVERIFY(gone->submit());
	gone->edit(u"!"_s, 1);
	gone->edit(u"ls"_s, 2);
	QVERIFY(gone->submit());
	gone->runCustomCommand(u"review"_s, u"x"_s);
	gone->withdraw(0);
	QTRY_COMPARE(pending.size(), 5);

	gone.reset();
	// One answer that fits every held request.
	const QJsonObject answer{{u"queued"_s, false},
	                         {u"message_id"_s, u"u9"_s},
	                         {u"text"_s, u"x"_s},
	                         {u"files"_s, QJsonArray()},
	                         {u"removed"_s, true},
	                         {u"images"_s, QJsonArray()}};
	for(const QJsonObject& request : std::as_const(pending))
	{
		f.fake.respond(request, answer);
	}

	QTest::qWait(SettleMs); // the answers are handled
	QVERIFY(f.fake.socket()->isValid());
}

void TestComposerModel::unknownSingleSlashTokenWarnsAndKeepsDraft()
{
	Fixture f;
	QSignalSpy toasts(&f.composer, &ComposerModel::toastRequested);

	f.type(u"/modles"_s);
	QVERIFY(!f.composer.submit());
	QCOMPARE(f.composer.text(), u"/modles"_s);
	QCOMPARE(toasts.count(), 1);
	QCOMPARE(toasts.first().at(0).toString(), u"warn"_s);
	QVERIFY(toasts.first().at(1).toString().contains(u"Unknown command /modles"_s));
	QVERIFY(toasts.first().at(1).toString().contains(u"/models"_s));
	QVERIFY(f.requestsOf(u"prompt"_s).isEmpty());

	toasts.clear();
	f.type(u"/zzzzzz"_s);
	QVERIFY(!f.composer.submit());
	QCOMPARE(f.composer.text(), u"/zzzzzz"_s);
	QCOMPARE(toasts.count(), 1);
	QCOMPARE(toasts.first().at(1).toString(), u"Unknown command /zzzzzz"_s);

	// Multi-segment file paths and multi-word lines are still sent as prompts.
	f.type(u"/etc/hosts"_s);
	QVERIFY(f.composer.submit());
	QTRY_COMPARE(f.requestsOf(u"prompt"_s).size(), 1);
	QCOMPARE(f.requestsOf(u"prompt"_s).first().value(u"text"_s).toString(), u"/etc/hosts"_s);
}

void TestComposerModel::slashArgumentCompletionsCoverPathsModelsAgentsVariantsAndSessions()
{
	Fixture f;
	f.dirMap.insert(u"."_s, QJsonObject{{u"path"_s, u"/work"_s}, {u"dirs"_s, QJsonArray{u"docs"_s, u"src"_s}}, {u"files"_s, QJsonArray{u"README.md"_s}}});
	f.dirMap.insert(u"src/"_s, QJsonObject{{u"path"_s, u"/work/src"_s}, {u"dirs"_s, QJsonArray{u"app"_s}}, {u"files"_s, QJsonArray{u"main.cpp"_s}}});

	// /cd: lists directories only, caches parent dir with 0 extra RPCs while typing, and drills into subdirectories on Tab.
	f.type(u"/cd "_s);
	QCOMPARE(f.composer.completionKind(), u"argument"_s);
	QCOMPARE(f.composer.completionCommand(), u"cd"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 2);
	const int listDirsAfterRoot = int(f.requestsOf(u"list_dirs"_s).size());
	QCOMPARE(f.requestsOf(u"list_dirs"_s).last().value(u"include_files"_s).toBool(), false);
	QCOMPARE(f.requestsOf(u"list_dirs"_s).last().value(u"cwd"_s).toString(), u"/work"_s);

	f.type(u"/cd s"_s);
	f.type(u"/cd sr"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1); // synchronous parent-dir cache hit!
	QTest::qWait(SearchSettleMs);
	QCOMPARE(int(f.requestsOf(u"list_dirs"_s).size()), listDirsAfterRoot);

	QVERIFY(!f.composer.acceptCompletionItem(0, false)); // directory never auto-submits
	QCOMPARE(f.composer.text(), u"/cd src/"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"src/app/"_s);

	// /export: offers default ref-session-<id>.md first, plus directories and files.
	f.dirMap.clear();
	f.dirs = {u"docs"_s};
	f.dirFiles = {u"old.md"_s};
	f.type(u"/export "_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 3);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"ref-session-ses_1.md"_s);
	QCOMPARE(f.requestsOf(u"list_dirs"_s).last().value(u"include_files"_s).toBool(), true);

	// /variant, /models, /agents.
	f.type(u"/variant "_s);
	QCOMPARE(f.composer.completions()->rowCount(), 3); // default, low, high
	QVERIFY(f.composer.acceptCompletionItem(1, true));  // Enter on leaf slash arg requests submit
	QCOMPARE(f.composer.text(), u"/variant low"_s);

	f.type(u"/model p/m#hi"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"p/m#high"_s);

	f.type(u"/agent pl"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"plan"_s);

	// /sessions and multi-token /close-session.
	proto::SessionInfo s1;
	s1.id = u"ses_1"_s;
	s1.name = u"alpha"_s;
	s1.title = u"First"_s;
	s1.cwd = u"/work"_s;
	s1.live = true;
	f.directory.update(s1);
	proto::SessionInfo s2;
	s2.id = u"ses_2"_s;
	s2.name = u"beta"_s;
	s2.title = u"Second"_s;
	s2.cwd = u"/work"_s;
	s2.live = true;
	f.directory.update(s2);
	f.type(u"/close-session al"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1);
	QVERIFY(!f.composer.acceptCompletionItem(0, false)); // Tab appends trailing space and keeps completing next token
	QCOMPARE(f.composer.text(), u"/close-session alpha "_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1); // "alpha" is excluded from second token!
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"beta"_s);
	QVERIFY(f.composer.acceptCompletionItem(0, true)); // Enter completes without extra space and submits
	QCOMPARE(f.composer.text(), u"/close-session alpha beta"_s);

	// Custom command @file completion.
	f.files = {u"src/main.rs"_s};
	f.type(u"/review please check @sr"_s);
	QCOMPARE(f.composer.completionKind(), u"file"_s);
	QTRY_COMPARE(f.composer.files()->rowCount(), 1);
	f.composer.acceptFile(0);
	QCOMPARE(f.composer.text(), u"/review please check @src/main.rs "_s);
}

void TestComposerModel::shellModeCompletionsAndHistoryFilterWork()
{
	Fixture f;
	f.history.push(u"normal prompt"_s);
	f.history.push(u"!cargo check --workspace"_s);
	f.history.push(u"another prompt"_s);
	f.binaries = {u"cargo"_s, u"cat"_s};
	f.dirs = {u"src"_s};
	f.dirFiles = {u"Cargo.toml"_s};

	f.type(u"!"_s);
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.completionKind(), u"none"_s); // quiet until typing or Tab

	// Up/Down in shell mode visits only `!`-prefixed history entries and restores shell mode at end.
	QVERIFY(f.composer.historyPrevious());
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"cargo check --workspace"_s);
	QVERIFY(f.composer.historyPrevious()); // stays browsing at oldest shell entry, skipping "normal prompt"
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"cargo check --workspace"_s);
	QVERIFY(f.composer.historyNext());
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), QString());

	// Tab on empty `!` triggers ShellCommand completion (!history + binaries).
	f.composer.triggerCompletion();
	QCOMPARE(f.composer.completionKind(), u"shellCommand"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 3); // !cargo check --workspace, cargo, cat
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"cargo check --workspace"_s);
	QCOMPARE(f.composer.completions()->index(1, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"cargo"_s);
	QCOMPARE(f.requestsOf(u"list_binaries"_s).last().value(u"limit"_s).toInt(), 50);

	// Accepting a binary in shell mode NEVER auto-submits, appends space, and transitions to ShellArg -> ShellPath fallback.
	QVERIFY(!f.composer.acceptCompletionItem(2, true));
	QCOMPARE(f.composer.text(), u"cat "_s);
	QCOMPARE(f.composer.completionKind(), u"shellArg"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 2); // src/, Cargo.toml
	QCOMPARE(f.composer.completionKind(), u"shellPath"_s);
	QVERIFY(!f.composer.acceptCompletionItem(1, true)); // accepting Cargo.toml never auto-submits shell!
	QCOMPARE(f.composer.text(), u"cat Cargo.toml "_s);
	QVERIFY(f.requestsOf(u"shell"_s).isEmpty());
}

void TestComposerModel::shellEscapeClipboardPipelinesDuplicateSessionsAndBackslashPathsWork()
{
	Fixture f;
	f.history.push(u"!cargo check --workspace"_s);
	f.binaries = {u"cargo"_s, u"rg"_s};
	f.dirMap.insert(u"src\\"_s, QJsonObject{{u"path"_s, u"/work/src"_s}, {u"dirs"_s, QJsonArray{u"bin"_s}}, {u"files"_s, QJsonArray{u"main.rs"_s}}});

	// 1) Escape exits shell mode while preserving draft text; leaveShell() (empty Backspace) clears and exits.
	f.type(u"!"_s);
	f.type(u"cargo test --lib"_s);
	QVERIFY(f.composer.shellMode());
	QVERIFY(f.composer.escape());
	QVERIFY(!f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"cargo test --lib"_s);
	f.composer.clearDraft();
	f.type(u"!"_s);
	QVERIFY(f.composer.shellMode());
	f.composer.leaveShell();
	QVERIFY(!f.composer.shellMode());
	QCOMPARE(f.composer.text(), QString());

	// 2) pasteFromClipboard() returns false in shell mode without attaching images; works again outside shell mode.
	QImage image(4, 4, QImage::Format_RGB32);
	image.fill(Qt::blue);
	QGuiApplication::clipboard()->setImage(image);
	f.type(u"!"_s);
	QVERIFY(!f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
	QCOMPARE(f.composer.text(), QString());
	QVERIFY(f.composer.escape());
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	f.composer.clearDraft();

	// 3) `!` history entries are excluded after `|` (`atLineStart == false`), and Tab opens completions after `| `.
	f.type(u"!"_s);
	f.type(u"echo hi | "_s);
	QCOMPARE(f.composer.completionKind(), u"none"_s);
	f.composer.triggerCompletion();
	QCOMPARE(f.composer.completionKind(), u"shellCommand"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 2); // cargo and rg only (no !history after pipe)
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"cargo"_s);
	QCOMPARE(f.composer.completions()->index(1, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"rg"_s);
	QVERIFY(!f.composer.acceptCompletionItem(1, false));
	QCOMPARE(f.composer.text(), u"echo hi | rg "_s);
	f.composer.clearDraft();
	f.composer.leaveShell();

	// 4) Duplicate session names in /close-session disambiguate via session ID without hiding the sibling.
	proto::SessionInfo dupA;
	dupA.id = u"ses_dup_1"_s;
	dupA.name = u"worker"_s;
	dupA.title = u"First Worker"_s;
	dupA.cwd = u"/work"_s;
	dupA.live = true;
	f.directory.update(dupA);
	proto::SessionInfo dupB = dupA;
	dupB.id = u"ses_dup_2"_s;
	dupB.title = u"Second Worker"_s;
	f.directory.update(dupB);

	f.type(u"/close-session work"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 2);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"ses_dup_1"_s);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::LabelRole).toString(), u"worker (ses_dup_1)"_s);
	QCOMPARE(f.composer.completions()->index(1, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"ses_dup_2"_s);
	QCOMPARE(f.composer.completions()->index(1, 0).data(composer::CompletionItemModel::LabelRole).toString(), u"worker (ses_dup_2)"_s);
	QVERIFY(!f.composer.acceptCompletionItem(0, false));
	QCOMPARE(f.composer.text(), u"/close-session ses_dup_1 "_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"ses_dup_2"_s);
	f.composer.clearDraft();

	// 5) Windows backslash path completion preserves `\` separator for files and subdirectories.
	f.type(u"!"_s);
	f.type(u"type src\\ma"_s);
	QCOMPARE(f.composer.completionKind(), u"shellPath"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"src\\main.rs"_s);
	QVERIFY(!f.composer.acceptCompletionItem(0, false));
	QCOMPARE(f.composer.text(), u"type src\\main.rs "_s);
	f.type(u"type src\\bi"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"src\\bin\\"_s);
}
void TestComposerModel::atomicImagePlaceholderHelpersSyncDraftAndAttachments()
{
	Fixture f;
	QImage img(2, 2, QImage::Format_RGB32);
	img.fill(Qt::green);
	QGuiApplication::clipboard()->setImage(img);
	f.type(u"look "_s);
	QVERIFY(f.composer.pasteFromClipboard());
	f.type(f.composer.text() + u"here"_s);
	QCOMPARE(f.composer.text(), u"look [Image 1] here"_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QCOMPARE(f.composer.snapCursor(6, 5), 14);
	const QVariantMap expanded = f.composer.expandSelection(2, 8);
	QVERIFY(expanded.value(u"changed"_s).toBool());
	QCOMPARE(expanded.value(u"start"_s).toInt(), 2);
	QCOMPARE(expanded.value(u"end"_s).toInt(), 14);
	QVERIFY(f.composer.deletePlaceholderAt(5, false)); // Delete at token start
	QCOMPARE(f.composer.text(), u"look here"_s);
	QCOMPARE(f.composer.cursor(), 5);
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
}
void TestComposerModel::midTextSlashReplacementAndShellWrapperCompletionWork()
{
	Fixture f;
	f.type(u"please check /comp later"_s);
	f.composer.edit(u"please check /comp later"_s, 18);
	QCOMPARE(f.composer.completionKind(), u"command"_s);
	QCOMPARE(f.composer.completionQuery(), u"comp"_s);
	QVERIFY(!f.composer.isStandaloneCommandTarget());
	f.composer.completeCommand(u"compact"_s, false);
	QCOMPARE(f.composer.text(), u"please check /compact later"_s);
	QCOMPARE(f.composer.cursor(), 21);
	QCOMPARE(f.composer.completionKind(), u"none"_s);
	f.type(u"please /ren Work"_s);
	f.composer.edit(u"please /ren Work"_s, 11);
	QCOMPARE(f.composer.completionKind(), u"command"_s);
	f.composer.completeCommand(u"rename"_s, true);
	QCOMPARE(f.composer.text(), u"please /rename Work"_s);
	QCOMPARE(f.composer.cursor(), 15);
	f.composer.clearDraft();
	f.type(u"/mod"_s);
	QVERIFY(f.composer.isStandaloneCommandTarget());
	f.composer.completeCommand(u"models"_s, false);
	QCOMPARE(f.composer.text(), u"/models"_s);
	f.composer.clearDraft();
	f.binaries = {u"docker"_s};
	f.type(u"!"_s);
	f.type(u"sudo -u root doc"_s);
	QCOMPARE(f.composer.completionKind(), u"shellCommand"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"docker"_s);
}

void TestComposerModel::imageNumberingResetsPerDraft()
{
	Fixture f;
	QImage img(4, 4, QImage::Format_RGB32);
	img.fill(Qt::red);
	QGuiApplication::clipboard()->setImage(img);

	// paste -> submit -> paste starts back at [Image 1].
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.text(), u"[Image 1] "_s);
	QVERIFY(f.composer.submit());
	QTRY_COMPARE(f.requestsOf(u"prompt"_s).size(), 1);
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.text(), u"[Image 1] "_s);

	// paste -> removeAttachment -> paste resets to [Image 1].
	f.composer.removeAttachment(0);
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.text(), u"[Image 1] "_s);

	// paste -> edit dropping the token -> paste resets to [Image 1].
	f.type(u"just words"_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.text(), u"just words [Image 1] "_s);

	// Partial deletion keeps rising ([Image 1]/[Image 2] -> [Image 3]); clearDraft() resets to [Image 1].
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.text(), u"just words [Image 1] [Image 2] "_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 2);
	f.composer.removeAttachment(0);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.attachments()->rowCount(), 2);
	QCOMPARE(f.composer.attachments()->index(0, 0).data(composer::AttachmentModel::TokenRole).toString(), u"[Image 2]"_s);
	QCOMPARE(f.composer.attachments()->index(1, 0).data(composer::AttachmentModel::TokenRole).toString(), u"[Image 3]"_s);
	QVERIFY(f.composer.text().contains(u"[Image 3]"_s));

	f.composer.clearDraft();
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.text(), u"[Image 1] "_s);
}

void TestComposerModel::undoRedoSyncAttachmentsAndHistoryAvoidsTokenCollision()
{
	Fixture f;
	QImage img(4, 4, QImage::Format_RGB32);
	img.fill(Qt::green);
	QGuiApplication::clipboard()->setImage(img);

	// Attach -> type word char-by-char -> undo restores "[Image 1] " with attachment -> undo restores "" -> redo.
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.text(), u"[Image 1] "_s);
	f.composer.edit(u"[Image 1] w"_s, 11);
	f.composer.edit(u"[Image 1] wo"_s, 12);
	f.composer.edit(u"[Image 1] wor"_s, 13);
	f.composer.edit(u"[Image 1] word"_s, 14);
	QVERIFY(f.composer.undo());
	QCOMPARE(f.composer.text(), u"[Image 1] "_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QVERIFY(f.composer.undo());
	QCOMPARE(f.composer.text(), QString());
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
	QVERIFY(!f.composer.undo());
	QVERIFY(f.composer.redo());
	QCOMPARE(f.composer.text(), u"[Image 1] "_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QVERIFY(f.composer.redo());
	QCOMPARE(f.composer.text(), u"[Image 1] word"_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);

	// Selection-delete/cut -> undo restores attachment and m_lastImageNumber == 1.
	f.type(QString());
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
	QVERIFY(f.composer.undo());
	QCOMPARE(f.composer.text(), u"[Image 1] word"_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.attachments()->rowCount(), 2);
	QCOMPARE(f.composer.attachments()->index(1, 0).data(composer::AttachmentModel::TokenRole).toString(), u"[Image 2]"_s);

	// Submit clears undo/redo history.
	QVERIFY(f.composer.submit());
	QTRY_COMPARE(f.requestsOf(u"prompt"_s).size(), 1);
	QVERIFY(!f.composer.undo());
	QVERIFY(!f.composer.redo());

	// History recall with "[Image 1] explain" + attach yields [Image 2].
	f.history.push(u"[Image 1] explain"_s);
	QVERIFY(f.composer.historyPrevious());
	QCOMPARE(f.composer.text(), u"[Image 1] explain"_s);
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.text(), u"[Image 1] explain [Image 2] "_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QCOMPARE(f.composer.attachments()->index(0, 0).data(composer::AttachmentModel::TokenRole).toString(), u"[Image 2]"_s);
}

void TestComposerModel::undoRedoSyncShellModeCanPasteAndUserEdited()
{
	Fixture f;
	QSignalSpy editedSpy(&f.composer, &ComposerModel::userEdited);
	QSignalSpy shellSpy(&f.composer, &ComposerModel::shellModeChanged);
	QSignalSpy draftSpy(&f.composer, &ComposerModel::draftChanged);

	// Empty undo/redo do not emit userEdited().
	QVERIFY(!f.composer.canUndo());
	QVERIFY(!f.composer.canRedo());
	QVERIFY(!f.composer.undo());
	QVERIFY(!f.composer.redo());
	QCOMPARE(editedSpy.count(), 0);

	// canPaste() reflects clipboard image, text, URLs, or empty state.
	QGuiApplication::clipboard()->setMimeData(new QMimeData());
	QVERIFY(!f.composer.canPaste());
	QImage img(4, 4, QImage::Format_RGB32);
	img.fill(Qt::yellow);
	QGuiApplication::clipboard()->setImage(img);
	QVERIFY(f.composer.canPaste());
	QGuiApplication::clipboard()->setText(u"hello"_s);
	QVERIFY(f.composer.canPaste());
	auto* urlMime = new QMimeData();
	urlMime->setUrls({QUrl::fromLocalFile(u"/tmp/example.txt"_s)});
	QGuiApplication::clipboard()->setMimeData(urlMime);
	QVERIFY(f.composer.canPaste());

	// 1) [Image 1] + Up to "!make" -> undo restores prompt mode + attachment; redo restores shell mode.
	f.history.push(u"!make"_s);
	QGuiApplication::clipboard()->setImage(img);
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QVERIFY(!f.composer.shellMode());
	f.composer.moveCursor(0);
	QVERIFY(f.composer.historyPrevious());
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"make"_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 0);
	editedSpy.clear();
	shellSpy.clear();
	draftSpy.clear();
	QVERIFY(f.composer.undo());
	QCOMPARE(editedSpy.count(), 1);
	QCOMPARE(shellSpy.count(), 1);
	QVERIFY(draftSpy.count() >= 1);
	QVERIFY(!f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"[Image 1] "_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QVERIFY(f.composer.canRedo());
	QVERIFY(f.composer.redo());
	QCOMPARE(editedSpy.count(), 2);
	QCOMPARE(shellSpy.count(), 2);
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"make"_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 0);

	// 2) "!cmd" + clearDraft() -> undo restores shell mode and text.
	f.composer.clearDraft();
	QVERIFY(!f.composer.shellMode());
	QVERIFY(f.composer.undo());
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"make"_s);

	// 3) escape() exiting shell mode (after dismissing completion) is undoable and emits draftChanged for canUndo.
	QVERIFY(f.composer.escape()); // dismisses shell completion matching "!make" in history
	QVERIFY(f.composer.shellMode());
	QVERIFY(f.composer.escape()); // exits shell mode
	QVERIFY(!f.composer.shellMode());
	QVERIFY(f.composer.canUndo());
	QVERIFY(f.composer.undo());
	QVERIFY(f.composer.shellMode());
	QCOMPARE(f.composer.text(), u"make"_s);

	// 4) Typing "!" -> undo leaves shell mode; redo re-enters shell mode.
	f.composer.clearDraft();
	f.type(u"!"_s);
	QVERIFY(f.composer.shellMode());
	QVERIFY(f.composer.undo());
	QVERIFY(!f.composer.shellMode());
	QVERIFY(f.composer.redo());
	QVERIFY(f.composer.shellMode());
}

void TestComposerModel::shellArgCompleteShellTrailingSpaceCacheAndFallbackWork()
{
	Fixture f;
	f.dirs = {u"src"_s};
	f.dirFiles = {u"Cargo.toml"_s};
	f.shellArgMap.insert(u"git "_s,
	                     QJsonArray{shellCompletionItemJson(u"checkout"_s, u"Switch branches"_s),
	                                shellCompletionItemJson(u"cherry-pick"_s, u"Apply commit"_s)});
	f.shellArgMap.insert(u"git ch"_s,
	                     QJsonArray{shellCompletionItemJson(u"checkout"_s, u"Switch branches"_s),
	                                shellCompletionItemJson(u"--format="_s, u"Output format"_s),
	                                shellCompletionItemJson(u"remote:"_s, u"Remote prefix"_s),
	                                shellCompletionItemJson(u"dir/"_s, u"Directory prefix"_s),
	                                shellCompletionItemJson(u"win\\"_s, u"Windows prefix"_s)});
	f.type(u"!"_s);
	f.type(u"git "_s);
	QCOMPARE(f.composer.completionKind(), u"shellArg"_s);
	QTRY_COMPARE(f.requestsOf(u"complete_shell"_s).size(), 1);
	QCOMPARE(f.requestsOf(u"complete_shell"_s).last().value(u"cwd"_s).toString(), u"/work"_s);
	QCOMPARE(f.requestsOf(u"complete_shell"_s).last().value(u"line"_s).toString(), u"git "_s);
	QCOMPARE(f.requestsOf(u"complete_shell"_s).last().value(u"cursor"_s).toInt(), 4);
	QCOMPARE(f.requestsOf(u"complete_shell"_s).last().value(u"limit"_s).toInt(), 50);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 2);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::IconRole).toString(), u"terminal"_s);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::DetailRole).toString(), u"Switch branches"_s);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::MonoRole).toBool(), true);
	QVERIFY(f.requestsOf(u"list_dirs"_s).isEmpty());

	// Typing forward filters cached items synchronously without flickering to empty, then updates on RPC.
	f.type(u"git ch"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 2); // interim filter keeps checkout and cherry-pick visible
	QTRY_COMPARE(f.requestsOf(u"complete_shell"_s).size(), 2);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 5);

	// Cache hit on exact same prefix makes 0 extra complete_shell RPCs (e.g. Esc + Tab).
	const int completeCount = int(f.requestsOf(u"complete_shell"_s).size());
	QVERIFY(f.composer.escape());
	QCOMPARE(f.composer.completionKind(), u"none"_s);
	f.composer.triggerCompletion();
	QCOMPARE(f.composer.completionKind(), u"shellArg"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 5);
	QTest::qWait(SearchSettleMs);
	QCOMPARE(int(f.requestsOf(u"complete_shell"_s).size()), completeCount);

	// Trailing space rules: `=`, `:`, `/`, `\\` do NOT append trailing space; normal value DOES append space and never submits.
	QVERIFY(!f.composer.acceptCompletionItem(1, true)); // --format=
	QCOMPARE(f.composer.text(), u"git --format="_s);
	f.type(u"git ch"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 5);
	QVERIFY(!f.composer.acceptCompletionItem(2, false)); // remote:
	QCOMPARE(f.composer.text(), u"git remote:"_s);
	f.type(u"git ch"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 5);
	QVERIFY(!f.composer.acceptCompletionItem(3, false)); // dir/
	QCOMPARE(f.composer.text(), u"git dir/"_s);
	f.type(u"git ch"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 5);
	QVERIFY(!f.composer.acceptCompletionItem(4, false)); // win\ (trailing backslash)
	QCOMPARE(f.composer.text(), u"git win\\"_s);
	f.type(u"git ch"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 5);
	QVERIFY(!f.composer.acceptCompletionItem(0, true)); // checkout -> appends space, never submits
	QCOMPARE(f.composer.text(), u"git checkout "_s);
	QVERIFY(f.requestsOf(u"shell"_s).isEmpty());

	// `-`-prefixed flag with empty complete_shell does NOT fall back to ListDirs.
	const int dirCountBeforeFlag = int(f.requestsOf(u"list_dirs"_s).size());
	f.type(u"git --"_s);
	QCOMPARE(f.composer.completionKind(), u"shellArg"_s);
	QTRY_COMPARE(f.requestsOf(u"complete_shell"_s).last().value(u"line"_s).toString(), u"git --"_s);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 0);
	QTest::qWait(SearchSettleMs);
	QCOMPARE(int(f.requestsOf(u"list_dirs"_s).size()), dirCountBeforeFlag);

	// Tab (triggerCompletion) triggers complete_shell cleanly even while debounce timer is pending.
	f.shellArgMap.insert(u"cargo c"_s, QJsonArray{shellCompletionItemJson(u"check"_s, u"Check package"_s)});
	f.type(u"cargo c"_s);
	const int beforeTab = int(f.requestsOf(u"complete_shell"_s).size());
	f.composer.triggerCompletion();
	QTRY_COMPARE(int(f.requestsOf(u"complete_shell"_s).size()), beforeTab + 1);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"check"_s);

	// Non-ASCII prefix sends UTF-8 byte offset as `cursor` (not UTF-16 code-unit length).
	const QString nonAsciiLine = u"git 你"_s;
	QCOMPARE(nonAsciiLine.size(), 5);
	QCOMPARE(nonAsciiLine.toUtf8().size(), 7);
	f.shellArgMap.insert(nonAsciiLine, QJsonArray{shellCompletionItemJson(u"status"_s)});
	f.type(nonAsciiLine);
	QTRY_COMPARE(f.requestsOf(u"complete_shell"_s).last().value(u"line"_s).toString(), nonAsciiLine);
	QCOMPARE(f.requestsOf(u"complete_shell"_s).last().value(u"cursor"_s).toInt(), 7);
	QTRY_COMPARE(f.composer.completions()->rowCount(), 1);
}

void TestComposerModel::explicitCommandSpansBindSnapDeleteUndoAndExpandReliably()
{
	Fixture f;
	proto::ServerConfig cfg = f.config.config();
	cfg.commands = {proto::CommandInfo{u"review"_s, u"Review code"_s, u"config"_s},
	                proto::CommandInfo{u"test"_s, u"Run tests"_s, u"config"_s}};
	f.config.apply(cfg);

	// 1) Literal /review (typed without completion) creates no span, is not blocked as unknown, and sends literally.
	f.type(u"/review"_s);
	QVERIFY(f.composer.rawCommandSpans().isEmpty());
	QSignalSpy toasts(&f.composer, &ComposerModel::toastRequested);
	QVERIFY(f.composer.submit());
	QTRY_COMPARE(f.requestsOf(u"prompt"_s).size(), 1);
	QCOMPARE(f.requestsOf(u"prompt"_s).last().value(u"text"_s).toString(), u"/review"_s);
	QVERIFY(f.requestsOf(u"expand_command"_s).isEmpty());
	QCOMPARE(toasts.count(), 0);

	// 2) Built-in completeCommand does NOT bind a CommandSpan; custom completeCommand DOES bind it.
	f.type(u"see /comp"_s);
	f.composer.completeCommand(u"compact"_s, false, false);
	QCOMPARE(f.composer.text(), u"see /compact"_s);
	QVERIFY(f.composer.rawCommandSpans().isEmpty());
	f.composer.clearDraft();

	f.type(u"look /rev here"_s);
	f.composer.edit(u"look /rev here"_s, 9);
	QSignalSpy spansChanged(&f.composer, &ComposerModel::commandSpansChanged);
	f.composer.completeCommand(u"review"_s, false, true);
	QCOMPARE(f.composer.text(), u"look /review here"_s);
	QCOMPARE(f.composer.rawCommandSpans().size(), 1);
	QCOMPARE(f.composer.rawCommandSpans().first().start, 5);
	QCOMPARE(f.composer.rawCommandSpans().first().end, 12);
	QCOMPARE(f.composer.rawCommandSpans().first().name, u"review"_s);
	QCOMPARE(f.composer.commandSpans().size(), 1);
	QCOMPARE(spansChanged.count(), 1);

	// 3) Snap, selection expansion, edit shifting, atomic deletion, and undo/redo sync.
	QCOMPARE(f.composer.snapCursor(6, 5), 12);
	QCOMPARE(f.composer.snapCursor(11, 12), 5);
	const QVariantMap expandedSel = f.composer.expandSelection(2, 8);
	QVERIFY(expandedSel.value(u"changed"_s).toBool());
	QCOMPARE(expandedSel.value(u"start"_s).toInt(), 2);
	QCOMPARE(expandedSel.value(u"end"_s).toInt(), 12);

	f.composer.edit(u"now look /review here"_s, 4);
	QCOMPARE(f.composer.rawCommandSpans().first().start, 9);
	QCOMPARE(f.composer.rawCommandSpans().first().end, 16);

	QVERIFY(f.composer.deletePlaceholderAt(16, true)); // Backspace at end removes /review + trailing space
	QCOMPARE(f.composer.text(), u"now look here"_s);
	QVERIFY(f.composer.rawCommandSpans().isEmpty());
	QVERIFY(f.composer.undo());
	QCOMPARE(f.composer.text(), u"now look /review here"_s);
	QCOMPARE(f.composer.rawCommandSpans().size(), 1);
	QCOMPARE(f.composer.rawCommandSpans().first().start, 9);
	QVERIFY(f.composer.redo());
	QVERIFY(f.composer.rawCommandSpans().isEmpty());
	f.composer.clearDraft();

	// 4) Leading bound custom command with trailing args + attached image expands with args and preserves image.
	QImage img(2, 2, QImage::Format_RGB32);
	img.fill(Qt::red);
	QGuiApplication::clipboard()->setImage(img);
	f.type(u"/rev"_s);
	f.composer.completeCommand(u"review"_s, true, true);
	f.composer.edit(u"/review the diff"_s, 16);
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.rawCommandSpans().size(), 1);
	QVERIFY(f.composer.submit());
	QTRY_COMPARE(f.requestsOf(u"expand_command"_s).size(), 1);
	QCOMPARE(f.requestsOf(u"expand_command"_s).last().value(u"name"_s).toString(), u"review"_s);
	QCOMPARE(f.requestsOf(u"expand_command"_s).last().value(u"args"_s).toString(), u"the diff [Image 1]"_s);
	QTRY_COMPARE(f.requestsOf(u"prompt"_s).size(), 2);
	QCOMPARE(f.requestsOf(u"prompt"_s).last().value(u"text"_s).toString(), u"expanded the diff [Image 1]"_s);
	QCOMPARE(f.requestsOf(u"prompt"_s).last().value(u"images"_s).toArray().size(), 1);
	QVERIFY(f.composer.rawCommandSpans().isEmpty());

	// 5) Mid-text multiple bound commands + literal /review + image expand left-to-right; failure restores all.
	f.expandMap.insert(u"review"_s, u"REV"_s);
	f.expandMap.insert(u"test"_s, u"TST"_s);
	f.type(u"please /rev and /te plus /review"_s);
	f.composer.edit(u"please /rev and /te plus /review"_s, 11);
	f.composer.completeCommand(u"review"_s, false, true);
	f.composer.edit(f.composer.text(), 22);
	f.composer.completeCommand(u"test"_s, false, true);
	f.composer.edit(f.composer.text() + u" "_s, static_cast<int>(f.composer.text().size() + 1));
	QVERIFY(f.composer.pasteFromClipboard());
	QCOMPARE(f.composer.rawCommandSpans().size(), 2);

	f.expandError = u"expand boom"_s;
	QSignalSpy failed(&f.composer, &ComposerModel::failed);
	QVERIFY(f.composer.submit());
	QTRY_COMPARE(failed.count(), 1);
	QCOMPARE(f.composer.text(), u"please /review and /test plus /review [Image 1] "_s);
	QCOMPARE(f.composer.attachments()->rowCount(), 1);
	QCOMPARE(f.composer.rawCommandSpans().size(), 2);
	QCOMPARE(f.composer.rawCommandSpans().at(0).name, u"review"_s);
	QCOMPARE(f.composer.rawCommandSpans().at(1).name, u"test"_s);

	f.expandError.clear();
	QVERIFY(f.composer.submit());
	QTRY_COMPARE(f.requestsOf(u"prompt"_s).size(), 3);
	QCOMPARE(f.requestsOf(u"prompt"_s).last().value(u"text"_s).toString(), u"please REV and TST plus /review [Image 1]"_s);
	QCOMPARE(f.requestsOf(u"prompt"_s).last().value(u"images"_s).toArray().size(), 1);
}

void TestComposerModel::attachmentModelExposesSizeAndLightboxItems()
{
	Fixture f;
	QTemporaryDir dir;
	QVERIFY(dir.isValid());
	const QString firstPath = dir.filePath(u"first.png"_s);
	const QString secondPath = dir.filePath(u"second.png"_s);
	QImage firstImg(4, 4, QImage::Format_RGBA8888);
	firstImg.fill(Qt::red);
	QVERIFY(firstImg.save(firstPath, "PNG"));
	QImage secondImg(8, 8, QImage::Format_RGBA8888);
	secondImg.fill(Qt::blue);
	QVERIFY(secondImg.save(secondPath, "PNG"));

	f.composer.attachUrls({QUrl::fromLocalFile(firstPath), QUrl::fromLocalFile(secondPath)});
	auto* model = qobject_cast<composer::AttachmentModel*>(f.composer.attachments());
	QVERIFY(model != nullptr);
	QCOMPARE(model->rowCount(), 2);
	QCOMPARE(model->roleNames().value(composer::AttachmentModel::SizeRole), QByteArray("size"));

	const qint64 firstExpectedSize = QFileInfo(firstPath).size();
	const qint64 secondExpectedSize = QFileInfo(secondPath).size();
	QCOMPARE(model->index(0, 0).data(composer::AttachmentModel::SizeRole).toLongLong(), firstExpectedSize);
	QCOMPARE(model->index(1, 0).data(composer::AttachmentModel::SizeRole).toLongLong(), secondExpectedSize);

	const QVariantList items = model->lightboxItems();
	QCOMPARE(items.size(), 2);
	const QVariantMap firstItem = items.at(0).toMap();
	const QVariantMap secondItem = items.at(1).toMap();
	QCOMPARE(firstItem.value(u"name"_s).toString(), u"first.png"_s);
	QCOMPARE(firstItem.value(u"size"_s).toLongLong(), firstExpectedSize);
	QCOMPARE(firstItem.value(u"token"_s).toString(), u"[Image 1]"_s);
	QVERIFY(firstItem.value(u"sourceUrl"_s).toString().startsWith(u"data:image/png;base64,"_s));
	QCOMPARE(secondItem.value(u"name"_s).toString(), u"second.png"_s);
	QCOMPARE(secondItem.value(u"size"_s).toLongLong(), secondExpectedSize);
	QCOMPARE(secondItem.value(u"token"_s).toString(), u"[Image 2]"_s);
	QVERIFY(secondItem.value(u"sourceUrl"_s).toString().startsWith(u"data:image/png;base64,"_s));
}

void TestComposerModel::completionChangedEmitsOnceBeforeModelReset()
{
	Fixture f;
	f.files = {u"src/main.rs"_s};
	QStringList events;
	int completionSignals = 0;
	QObject::connect(&f.composer, &ComposerModel::completionChanged, &f.composer, [&] {
		++completionSignals;
		events.append(u"completion:%1"_s.arg(f.composer.completionKind()));
	});
	QObject::connect(f.composer.completions(), &QAbstractItemModel::modelReset, &f.composer, [&] {
		events.append(u"completionsReset"_s);
	});
	QObject::connect(f.composer.files(), &QAbstractItemModel::modelReset, &f.composer, [&] {
		events.append(u"filesReset"_s);
	});

	// 1) CommandArg -> None: completionChanged("none") precedes completionsReset.
	f.type(u"/agent "_s);
	QCOMPARE(completionSignals, 1);
	QCOMPARE(f.composer.completions()->rowCount(), 2);
	events.clear();
	completionSignals = 0;

	f.type(u"plain"_s);
	QCOMPARE(completionSignals, 1);
	QCOMPARE(events, (QStringList{u"completion:none"_s, u"completionsReset"_s}));

	// 2) CommandArg -> Command: completionChanged("command") precedes completionsReset.
	f.type(u"/agent "_s);
	QCOMPARE(f.composer.completions()->rowCount(), 2);
	events.clear();
	completionSignals = 0;

	f.type(u"/mo"_s);
	QCOMPARE(completionSignals, 1);
	QCOMPARE(events, (QStringList{u"completion:command"_s, u"completionsReset"_s}));

	// 3) CommandArg -> File -> None: completionChanged precedes completionsReset and filesReset.
	f.type(u"/agent "_s);
	QCOMPARE(f.composer.completions()->rowCount(), 2);
	events.clear();
	completionSignals = 0;

	f.type(u"@ma"_s);
	QCOMPARE(completionSignals, 1);
	QCOMPARE(events, (QStringList{u"completion:file"_s, u"completionsReset"_s}));
	QTRY_COMPARE(f.composer.files()->rowCount(), 1);
	events.clear();
	completionSignals = 0;

	f.type(QString());
	QCOMPARE(completionSignals, 1);
	QCOMPARE(events, (QStringList{u"completion:none"_s, u"filesReset"_s}));
}

void TestComposerModel::goalSlashCompletionsCoverSubcommandsFilesRemoveAndClear()
{
	Fixture f;
	f.files = {u"src/a.rs"_s, u"docs/my notes.md"_s, u"docs/sub/"_s};
	QJsonObject info = infoJson();
	info.insert(u"goal"_s, QJsonObject{{u"text"_s, u"Keep clean"_s}, {u"files"_s, QJsonArray{u"src/a.rs"_s, u"docs/my notes.md"_s}}});
	f.fake.send({{u"kind"_s, u"event"_s}, {u"session_id"_s, u"ses_1"_s}, {u"event"_s, QJsonObject{{u"type"_s, u"info"_s}, {u"info"_s, info}}}});
	QTRY_VERIFY(f.controller.info().goal.has_value());

	auto values = [&f] {
		QStringList out;
		for(int i = 0; i < f.composer.completions()->rowCount(); ++i)
		{
			out.append(f.composer.completions()->index(i, 0).data(composer::CompletionItemModel::ValueRole).toString());
		}
		return out;
	};

	f.type(u"/goal "_s);
	QCOMPARE(f.composer.completionKind(), u"argument"_s);
	QCOMPARE(values(), (QStringList{u"show"_s, u"text"_s, u"add"_s, u"files"_s, u"remove"_s, u"clear"_s}));

	// Subcommand alias "rm" matches "remove".
	f.type(u"/goal rm"_s);
	QCOMPARE(values(), (QStringList{u"remove"_s}));

	f.type(u"/goal "_s);

	// Accepting "add" via Enter does not auto-submit and opens file completion.
	QVERIFY(!f.composer.acceptCompletionItem(2, true));
	QCOMPARE(f.composer.text(), u"/goal add "_s);
	QTRY_COMPARE(values(), (QStringList{u"src/a.rs"_s, u"\"docs/my notes.md\""_s, u"docs/sub/"_s}));
	QCOMPARE(f.composer.files()->rowCount(), 0); // @ mentions model stays untouched

	// Multi-arg completion excludes already-picked path.
	f.type(u"/goal add src/a.rs "_s);
	QTRY_COMPARE(values(), (QStringList{u"\"docs/my notes.md\""_s, u"docs/sub/"_s}));

	// /goal remove completes bound files and quotes spaces.
	f.type(u"/goal remove "_s);
	QCOMPARE(values(), (QStringList{u"src/a.rs"_s, u"\"docs/my notes.md\""_s}));

	// /goal clear offers text and files.
	f.type(u"/goal clear "_s);
	QCOMPARE(values(), (QStringList{u"text"_s, u"files"_s}));
}

void TestComposerModel::agentArgCompletionLocalizesBuiltinDefaultsAndKeepsOverrides()
{
	class AgentsTranslator final : public QTranslator
	{
	public:
		bool isEmpty() const override { return false; }
		QString translate(const char* context, const char* sourceText, const char* disambiguation = nullptr, int n = -1) const override
		{
			Q_UNUSED(disambiguation);
			Q_UNUSED(n);
			if(QLatin1StringView(context) != "AgentsDialog"_L1)
			{
				return {};
			}
			const QLatin1StringView src(sourceText);
			if(src == "Default agent with full tool access."_L1)
			{
				return u"默认智能体，拥有完整工具权限。"_s;
			}
			if(src == "Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates."_L1)
			{
				return u"配置与更新 ref 自身：管理 ref.json、profiles.json 与远程订阅、技能、MCP 服务器、供应商、权限、延迟、自定义智能体、命令、发布说明和自更新。"_s;
			}
			return {};
		}
	};

	const QJsonObject customConfig{
		{u"config"_s,
		 QJsonObject{
			 {u"agents"_s,
			  QJsonArray{
				  QJsonObject{{u"name"_s, u"build"_s}, {u"description"_s, u"  Default agent with full tool access.  "_s}},
				  QJsonObject{{u"name"_s, u"plan"_s}, {u"description"_s, u"Custom plan override"_s}},
				  QJsonObject{{u"name"_s, u"ref"_s}, {u"description"_s, u"Configures and updates ref itself: manages ref.json, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates."_s}},
				  QJsonObject{{u"name"_s, u"reviewer"_s}, {u"description"_s, u"Default agent with full tool access."_s}}}},
			 {u"default_agent"_s, u"build"_s},
			 {u"models"_s,
			  QJsonArray{QJsonObject{{u"provider"_s, u"p"_s},
			                         {u"provider_name"_s, u"Provider"_s},
			                         {u"id"_s, u"m"_s},
			                         {u"name"_s, u"Model M"_s},
			                         {u"variants"_s, QJsonArray{u"low"_s, u"high"_s}}}}},
			 {u"commands"_s, QJsonArray()}}}};

	AgentsTranslator translator;
	QCoreApplication::installTranslator(&translator);
	const auto cleanupTranslator = qScopeGuard([&translator] { QCoreApplication::removeTranslator(&translator); });

	Fixture f(customConfig);
	f.type(u"/agent "_s);
	QCOMPARE(f.composer.completions()->rowCount(), 4);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::DetailRole).toString(),
	         u"默认智能体，拥有完整工具权限。"_s);
	QCOMPARE(f.composer.completions()->index(1, 0).data(composer::CompletionItemModel::DetailRole).toString(),
	         u"Custom plan override · active"_s);
	QCOMPARE(f.composer.completions()->index(2, 0).data(composer::CompletionItemModel::DetailRole).toString(),
	         u"配置与更新 ref 自身：管理 ref.json、profiles.json 与远程订阅、技能、MCP 服务器、供应商、权限、延迟、自定义智能体、命令、发布说明和自更新。"_s);
	QCOMPARE(f.composer.completions()->index(3, 0).data(composer::CompletionItemModel::DetailRole).toString(),
	         u"Default agent with full tool access."_s);

	// Filtering matches both localized Chinese and original English description.
	f.type(u"/agent 远程订阅"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"ref"_s);

	f.type(u"/agent skills"_s);
	QCOMPARE(f.composer.completions()->rowCount(), 1);
	QCOMPARE(f.composer.completions()->index(0, 0).data(composer::CompletionItemModel::ValueRole).toString(), u"ref"_s);
}

QTEST_MAIN(TestComposerModel)
#include "tst_composer_model.moc"
