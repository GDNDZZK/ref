// Adapted from an early version of LightBlueCube/qutie
#include "session/conversation_model.h"
#include "session/markdown_importer.h"
#include "session/preview_image.h"
#include "session_test_data.h"

#include "proto/parse.h"
#include <QFile>
#include <QGuiApplication>
#include <QSet>
#include <QTextDocument>
#include <QJsonDocument>
#include <QAbstractItemModelTester>
#include <QSignalSpy>
#include <QTest>

using namespace Qt::StringLiterals;
using refgui::proto::Delta;
using refgui::proto::ToolState;
using refgui::session::Block;
using refgui::session::ConversationModel;
using refgui::session::kindName;
using refgui::session::ImageReferences;
using refgui::session::importMarkdown;
using refgui::session::previewId;
using refgui::session::previewPicture;
using namespace refgui::test;

namespace
{

int streamingRowCount(const ConversationModel& model)
{
	int count = 0;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		count += model.index(row).data(ConversationModel::StreamingRole).toBool() ? 1 : 0;
	}
	return count;
}

} // namespace

class TestConversationModel : public QObject
{
	Q_OBJECT

private slots:
	void splitsAssistantTextIntoBlocks();
	void markdownTimeEndTracksWholeMessage();
	void indexesPartReferencesOnce();
	void preservesPreviewPositions();
	void interleavesReasoningTextAndTools();
	void marksOnlyTheLastBlockStreaming();
	void streamsDeltasWithoutReset();
	void splitsFencesAcrossDeltas();
	void releasesHeldLineWhenMessageEnds();
	void appendedPartEndsStreamingOfThePartBefore();
	void toolStateChangesUpdateTheRow();
	void streamingToolInputShowsPurposeEarly();
	void showsErrorsExceptAbort();
	void describesUserMessagesBySource();
	void opensTurnsOnlyForTurnSources();
	void removeUpdatesOpensTurn();
	void prependKeepsRowsBelow();
	void resetReplacesEverything();
	void replacingHistoryTouchesOnlyWhatChanged();
	void replacingHistoryWithTheSameLeavesTheRows();
	void ignoresUnknownMessages();
	void replacingAMessageKeepsRowIdentity();
	void everyMessageEndsWithAMetaLine();
	void formatsMetaModelIdWithOptionalProvider();
	void marksMessagesBeforeTheLastCompaction();
	void keepsTheTailErrorLast();
	void hidesTheTailErrorTheLastMessageShows();
	void togglesFoldingAgainstTheDefault();
	void carriesToolMetaAndImages();
	void givesMessageTexts();
	void summarisesWhatToolsAskOfTheUser();
	void givesMarkdownSourceRaw();
	void exposesEditWarningsFromFixture();
	void attachesAndClearsPermissionPreview();
	void splitsMarkdownTablesAndStreamsRows();
	void slidingWindowResetAndSeqLookup();
	void prependAndAppendWithHysteresisEviction();
	void configurableWindowAndUnlimitedBehavior();
	void trimSignalsAndUnendedExemption();
	void marksEarlierWindowStaleWhenLastCompactionSeqIsOutsideWindow();
	void preservesLastCompactionSeqAcrossEvictionAndFallbackScan();
	void splitsMathBlocksAndStreamsRows();
	void stripsSessionEnvelopesAndParsesRichBlocks();
	void exposesSenderIdAndRichBlocksAndFoldsSessionMessages();
	void compactionDisplayPreservesRawText();
	void exposesPeerMessageIdAndSessionToolRichBlocks();
	void looksUpSeqOfMessageAndToolMatches();
	void svgFenceClosureSurvivesFinishAndRewrites();
};

void TestConversationModel::markdownTimeEndTracksWholeMessage()
{
	ConversationModel model;
	const QString markdown = u"![a][r]\n\n```\n[r]: code\n```\n\n|images|alt|\n|---|---|\n|![b][r]|abc|\n\n[r]: first\n[r]: last"_s;
	auto message = assistant(u"a:b"_s, {text(markdown), text(u"trailing"_s)}, false);
	model.setMessage(message);
	QVERIFY(!roleOf(model, 0, ConversationModel::StreamingRole).toBool());
	QCOMPARE(roleOf(model, 0, ConversationModel::TimeEndRole).toLongLong(), 0);
	QVERIFY(model.allImages().isEmpty());
	QVERIFY(roleOf(model, 0, ConversationModel::PreviewContextRole).toMap().isEmpty());
	message.timeEnd = 42;
	model.setMessage(message);
	QCOMPARE(roleOf(model, 0, ConversationModel::TimeEndRole).toLongLong(), 42);
	QCOMPARE(roleOf(model, 2, ConversationModel::KindRole).toString(), u"table"_s);
	const auto initial = model.allImages(); // no delegate has been instantiated
	QCOMPARE(initial.size(), 2);
	QVERIFY(model.allImages(false).isEmpty());
	QCOMPARE(initial.first().toMap().value(u"name"_s).toString(), u"a"_s);
	QCOMPARE(initial.last().toMap().value(u"name"_s).toString(), u"b"_s);
	QCOMPARE(initial.last().toMap().value(u"cell"_s).toInt(), 2);
	const auto refs = [&](int row) {
		return roleOf(model, row, ConversationModel::PreviewContextRole).toMap().value(u"references"_s).value<refgui::session::ImageReferences>();
	};
	const auto original = refs(0);
	QCOMPARE(initial.first().toMap().value(u"id"_s).toString(), previewId(message.id, 0, u"first"_s));
	QCOMPARE(initial.last().toMap().value(u"id"_s), initial.first().toMap().value(u"id"_s));
	QCOMPARE(original.stats().indexCalls, 2ULL);
	QVERIFY(refs(0).pool == refs(2).pool);
	model.setPreviewImages(2, message.id, 0, {initial.last()});
	model.setPreviewImages(0, message.id, 0, {initial.first()});
	QCOMPARE(model.allImages().size(), 2);
	QCOMPARE(model.allImages().first().toMap().value(u"segment"_s).toInt(), 0);
	message.parts.append(tool(u"read"_s, u"reading"_s, ToolState::Running));
	model.setMessage(message);
	QVERIFY(model.setPart(message.id, 2, tool(u"read"_s, u"reading"_s, ToolState::Done, u"result"_s)));
	QCOMPARE(model.allImages().size(), 2);
	QVERIFY(refs(2).pool == original.pool);
	QCOMPARE(original.stats().indexCalls, 2ULL);
	const QVariantList stale{model.allImages().first()};
	QSignalSpy evicted(&model, &ConversationModel::messagesEvicted);
	// Eviction is per message, after installation of the new rows. Resetting from
	// 'other' back to the reply evicts 'other' and must already expose the reply.
	connect(&model, &ConversationModel::messagesEvicted, this, [&](const QStringList& ids) {
		if(ids == QStringList{message.id})
		{
			QVERIFY(model.allImages().isEmpty());
		}
		else
		{
			QCOMPARE(ids, QStringList{u"other"_s});
			QCOMPARE(model.allImages(), initial);
		}
	});
	model.replaceHistory({message});
	QCOMPARE(model.allImages().size(), 2);
	QVERIFY(refs(0).pool == original.pool);
	QCOMPARE(original.stats().indexCalls, 2ULL);
	QVERIFY(evicted.isEmpty());
	model.replaceHistory({});
	QCOMPARE(evicted.size(), 1);
	QCOMPARE(evicted.last().first().toStringList(), QStringList{message.id});
	QVERIFY(model.allImages().isEmpty());
	model.reset({message});
	model.reset({user(u"other"_s, u"jump"_s)});
	QCOMPARE(evicted.size(), 2);
	QCOMPARE(evicted.last().first().toStringList(), QStringList{message.id});
	model.reset({message});
	QCOMPARE(evicted.size(), 3);
	QCOMPARE(evicted.last().first().toStringList(), QStringList{u"other"_s});
	QSignalSpy parts(&model, &ConversationModel::previewPartsEvicted);
	const auto resetRefs = refs(0);
	const auto beforePacing = resetRefs.stats();
	model.setPreviewPacing(message.id, 0, true);
	model.setPreviewImages(0, message.id, 0, stale);
	QVERIFY(model.allImages().isEmpty());
	QCOMPARE(resetRefs.stats().indexCalls, beforePacing.indexCalls);
	QCOMPARE(resetRefs.stats().collections, beforePacing.collections);
	model.setPreviewPacing(message.id, 0, false);
	QString changed = markdown;
	changed.replace(u"[r]: first"_s, u"[r]: revised"_s);
	message.parts[0] = text(changed);
	model.setMessage(message);
	QVERIFY(refs(0).pool != resetRefs.pool);
	QVERIFY(refs(0).pool == refs(2).pool);
	model.setPreviewImages(0, message.id, 0, stale);
	model.setPreviewImages(2, message.id, 0, {initial.last()});
	const auto revised = model.allImages();
	QCOMPARE(revised.size(), 2);
	for(const auto& entry : revised)
	{
		QCOMPARE(entry.toMap().value(u"id"_s).toString(), previewId(message.id, 0, u"revised"_s));
	}
	message.parts[0] = text(u"![new](new)"_s);
	model.setMessage(message);
	model.setPreviewImages(0, message.id, 0, stale);
	QCOMPARE(model.allImages().size(), 1);
	QCOMPARE(model.allImages().first().toMap().value(u"id"_s).toString(), refgui::session::previewId(message.id, 0, u"new"_s));
	const qsizetype beforeAbort = parts.size();
	message.error = u"aborted"_s;
	model.setMessage(message);
	QCOMPARE(parts.size(), beforeAbort + 1);
	QCOMPARE(parts.last().first().toStringList(), QStringList{u"a:b:m0"_s});
	QCOMPARE(evicted.size(), 3); // abort evicts a part, not the message
	QVERIFY(model.allImages().isEmpty());
	QCOMPARE(roleOf(model, 0, ConversationModel::TimeEndRole).toLongLong(), 0);
}

void TestConversationModel::indexesPartReferencesOnce()
{
	for(bool longHit : {false, true})
	{
		const QString negative = u"`![not][r]`"_s;
		QString part = u"|"_s + negative + u'|' + u"h|"_s.repeated(99) + u"\n|"_s + u"---|"_s.repeated(100) + u'\n';
		const auto cellAt = [longHit](int i) {
			return (longHit ? u"[![%1][r]][o]"_s : u"![%1][r]"_s).arg(i);
		};
		const auto bytes = [](const QString& cell) {
			return static_cast<quint64>(refgui::session::prepareMarkdown(cell, true, true).text.toUtf8().size());
		};
		quint64 expectedBytes = bytes(negative);
		for(int i = 0; i < 10000; ++i)
		{
			const QString cell = cellAt(i);
			expectedBytes += bytes(cell);
			part += u'|' + cell;
			if(i % 100 == 99)
			{
				part += u"|\n"_s;
			}
		}
		const QString chunk(256 * 1024, u'x');
		const QString src = longHit ? chunk + u"(&)"_s : u"short"_s;
		if(longHit)
		{
			part += u"\n[r]: "_s + chunk + u"\\(&amp;\\) \""_s + chunk + u"&amp;\"\n[o]: "_s + chunk.repeated(2) + u"\\(&amp;\\)"_s;
		}
		else
		{
			part += u"\n[unused]: "_s + chunk.repeated(4) + u"\n[r]: short"_s;
		}
		ConversationModel model;
		const QString mid = u"a:b"_s;
		model.setMessage(assistant(mid, {text(part)}));
		QCOMPARE(roleOf(model, 0, ConversationModel::TableHeadersRole).toStringList().size(), 100);
		const auto refs = roleOf(model, 0, ConversationModel::PreviewContextRole).toMap().value(u"references"_s).value<ImageReferences>();
		QVERIFY(model.allImages(false).isEmpty());
		model.setPreviewPacing(mid, 0, true);
		QVERIFY(model.allImages(true).isEmpty());
		model.setPreviewPacing(mid, 0, false);
		QCOMPARE(refs.stats().collections, 0ULL);
		QCOMPARE(refs.stats().indexCalls, 0ULL);
		const auto gallery = model.allImages(true);
		QCOMPARE(gallery.size(), 10000);
		const QString id = previewId(mid, 0, src);
		for(int i = 0; i < 10000; ++i)
		{
			const auto picture = gallery.at(i).toMap();
			QCOMPARE(picture.value(u"name"_s).toString(), QString::number(i));
			QCOMPARE(picture.value(u"cell"_s).toInt(), i + 100);
			QCOMPARE(picture.value(u"id"_s).toString(), id);
		}
		const auto stats = refs.stats();
		QCOMPARE(stats.collections, 1ULL);
		QCOMPARE(stats.collectionBytes, static_cast<quint64>(part.toUtf8().size()));
		QCOMPARE(stats.localParseBytes, expectedBytes);
		QCOMPARE(stats.indexCalls, 10001ULL); // Includes the code-only negative in the header.
		QCOMPARE(stats.definitionBinds, 2ULL);
		QCOMPARE(stats.definitionDigests, 2ULL);

		QTextDocument doc;
		for(int pass = 0; pass < 2; ++pass)
		{
			for(int i : {0, 97, 9999})
			{
				const QString cell = cellAt(i);
				const auto result = importMarkdown(&doc, refs.source(cell), {}, {true, true, refs.pool});
				QCOMPARE(result.inlineImages.size(), 1);
				const auto& image = result.inlineImages.first();
				QCOMPARE(previewId(mid, 0, image), id);
				QCOMPARE(image.alt, QString::number(i));
				if(longHit)
				{
					QCOMPARE(image.outerHref, chunk.repeated(2) + u"(&)"_s);
					QCOMPARE(image.title, chunk + u'&');
				}
				expectedBytes += bytes(cell);
			}
			QCOMPARE(refs.stats().localParseBytes, expectedBytes);
		}
		const QString html = u"![<b>styled</b>][r]"_s;
		const auto styled = importMarkdown(&doc, html, {}, {true, true, refs.pool});
		QCOMPARE(styled.inlineImages.size(), 1);
		QCOMPARE(styled.inlineImages.first().alt, u"styled"_s);
		expectedBytes += 2 * bytes(html);
		QCOMPARE(model.allImages(true), gallery);
		const auto after = refs.stats();
		QCOMPARE(after.localParseBytes, expectedBytes);
		QCOMPARE(after.collections, stats.collections);
		QCOMPARE(after.indexCalls, stats.indexCalls);
		QCOMPARE(after.definitionBinds, stats.definitionBinds);
		QCOMPARE(after.definitionDigests, stats.definitionDigests);
	}
}

void TestConversationModel::preservesPreviewPositions()
{
	using Model = ConversationModel;
	auto request = user(u"u"_s, u"look"_s);
	request.parts.append(refgui::proto::ImagePart{.image = {.mime = u"image/png"_s, .data = {}, .id = u"u:1:0"_s}, .name = u"shot"_s});
	refgui::proto::ToolPart finished{.callId = u"c"_s, .name = u"read"_s, .state = ToolState::Done, .time = 5};
	finished.images = {refgui::proto::ImageData{.mime = u"image/png"_s, .data = {}, .id = u"m:2:0"_s}};
	const QString markdown = u"![first][r] ![$x^2$](same) [link][r] ![missing][none]\n\n"
		"```\n![ignored](bad)\n```\n\n$$x$$\n\n"
		"|![head][r]|B|\n|---|---|\n|![a\\|b][r] ![rep][r]|\n|`x|y`|![][r]|![cut](bad)|\n\n"
		"|A|B|\n|---|---|\n|![`x|y`][r]|tail|\n\n[r]: same \"title\""_s;
	auto reply = assistant(u"m"_s, {text(u"lead"_s), text(markdown), finished, text(u"![end][r]\n\n[r]: same"_s)});
	const auto previewRows = [](const Model& model) {
		QList<int> rows;
		for(int row = 0; row < model.rowCount(); ++row)
		{
			if(!model.index(row).data(Model::PreviewContextRole).toMap().isEmpty())
			{
				rows.append(row);
			}
		}
		return rows;
	};
	const auto refsAt = [](const Model& model, int row) {
		return model.index(row).data(Model::PreviewContextRole).toMap().value(u"references"_s).value<ImageReferences>();
	};
	Model model;
	model.reset({request, reply});
	const auto rows = previewRows(model);
	QCOMPARE(rows.size(), 4);
	const auto refs = refsAt(model, rows.first());
	QVERIFY(refs.pool == refsAt(model, rows.at(2)).pool);
	QVERIFY(refs.pool != refsAt(model, rows.last()).pool);
	const auto expected = model.allImages(true);
	QCOMPARE(expected.size(), 10);
	const auto standard = model.allImages(false);
	QCOMPARE(standard.size(), 2);
	QCOMPARE(expected.first(), standard.first());
	QCOMPARE(expected.at(8), standard.last());
	QCOMPARE(expected.first().toMap().value(u"id"_s).toString(), u"u:1:0"_s);
	QCOMPARE(expected.at(8).toMap().value(u"id"_s).toString(), u"m:2:0"_s);
	const QStringList names{u"first"_s, u"x²"_s, u"head"_s, u"a|b"_s, u"rep"_s, u"Image"_s, u"x|y"_s, u"end"_s};
	const QList<int> cells{0, 0, 0, 2, 2, 5, 2, 0};
	const QList<int> rowIndices{0, 0, 1, 1, 1, 1, 2, 3};
	QSet<QString> tokens;
	for(int i = 0; i < names.size(); ++i)
	{
		const int part = i == 7 ? 3 : 1;
		const int row = rows.at(rowIndices.at(i));
		const int segment = part == 3 ? 0 : row - rows.first();
		const auto picture = expected.at(i == 7 ? 9 : i + 1).toMap();
		const auto id = previewId(reply.id, part, u"same"_s);
		QCOMPARE(picture.value(u"id"_s).toString(), id);
		QCOMPARE(picture.value(u"name"_s).toString(), names.at(i));
		QCOMPARE(picture.value(u"cell"_s).toInt(), cells.at(i));
		QCOMPARE(picture.value(u"segment"_s).toInt(), segment);
		QCOMPARE(picture.value(u"revision"_s).toString(), refsAt(model, row).revision);
		const QString token = picture.value(u"token"_s).toString();
		QCOMPARE(token, id + u":%1:%2:%3"_s.arg(segment).arg(cells.at(i)).arg(i == 1 || i == 4 ? 1 : 0));
		QVERIFY(!tokens.contains(token));
		tokens.insert(token);
	}

	// Simulate real delegates, not a replay of the model's own gallery entries.
	for(bool partial : {false, true})
	{
		Model other;
		other.reset({request, reply});
		const auto isolated = refsAt(other, rows.first());
		QVERIFY(isolated.pool != refs.pool);
		QTextDocument doc;
		for(auto it = rows.crbegin(); it != rows.crend(); ++it)
		{
			const auto index = other.index(*it);
			const auto context = index.data(Model::PreviewContextRole).toMap();
			const auto local = refsAt(other, *it);
			const int part = index.data(Model::PartIndexRole).toInt();
			QStringList texts = index.data(Model::TableHeadersRole).toStringList();
			if(texts.isEmpty())
			{
				texts.append(index.data(Model::ContentRole).toString());
			}
			else
			{
				const auto table = index.data(Model::TableRowsRole).toList();
				for(const auto& row : table)
				{
					texts += row.toStringList();
				}
			}
			for(int cell = static_cast<int>(texts.size()) - 1; cell >= 0; --cell)
			{
				if(partial && cell != 2)
				{
					continue;
				}
				const auto result = importMarkdown(&doc, texts.at(cell), {}, {true, true, local.pool});
				QVariantList entries;
				for(const auto& image : result.inlineImages)
				{
					const QString name = image.alt.isEmpty() ? u"Image"_s : image.alt;
					entries.append(previewPicture(context, previewId(reply.id, part, image), name, cell, entries.size()));
				}
				other.setPreviewImages(*it, reply.id, part, entries);
			}
		}
		QCOMPARE(other.allImages(true), expected);
		QCOMPARE(isolated.stats().indexCalls, partial ? 3ULL : 0ULL);
	}

	// Insert rows ahead of the part, first via a message update, then a history diff.
	const auto calls = refs.stats().indexCalls;
	reply.parts[0] = text(u"lead\n\n```\ncode\n```\n\nafter"_s);
	model.setMessage(reply);
	const auto shifted = previewRows(model);
	QCOMPARE(shifted.size(), rows.size());
	QVERIFY(shifted.first() > rows.first());
	QVERIFY(refsAt(model, shifted.first()).pool == refs.pool);
	QCOMPARE(model.allImages(true), expected);
	model.replaceHistory({user(u"past"_s, u"past"_s), request, reply});
	QVERIFY(refsAt(model, previewRows(model).first()).pool == refs.pool);
	QCOMPARE(model.allImages(true), expected);
	QCOMPARE(refs.stats().indexCalls, calls);

	Model window;
	window.reset({reply}, 3, 1);
	std::weak_ptr<refgui::session::ImageReferencePool> weak;
	{
		const auto snapshot = refsAt(window, previewRows(window).first());
		weak = snapshot.pool;
		window.prependPage({request}, 0);
		QCOMPARE(window.allImages(true), expected);
		window.appendPage({user(u"next"_s, u"next"_s)}, 2);
		QCOMPARE(window.allImages(true), expected);
		QCOMPARE(window.trimToTail(1), (QStringList{request.id, reply.id}));
		QVERIFY(window.allImages(true).isEmpty());
		QVERIFY(!weak.expired());
	}
	QVERIFY(weak.expired());
}

void TestConversationModel::splitsAssistantTextIntoBlocks()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	model.setMessage(user(u"u1"_s, u"Fix it"_s));
	model.setMessage(assistant(u"a1"_s, {text(u"Change this:\n\n```cmake\nqt_add_qml_module()\n```\n\nThen rebuild."_s)}));

	const QStringList expected{
		u"user:Fix it"_s,
		u"markdown:Change this:"_s,
		u"code:qt_add_qml_module()@cmake"_s,
		u"markdown:Then rebuild."_s,
	};
	QCOMPARE(render(model), expected);
	QCOMPARE(streamingRowCount(model), 0);
}

void TestConversationModel::interleavesReasoningTextAndTools()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	model.setMessage(assistant(u"a1"_s,
	                           {reasoning(u"Need to look at main."_s),
	                            text(u"Reading.\n```\nx"_s), // an unclosed fence ends with its part
	                            tool(u"bash"_s, u"run ls"_s, ToolState::Done, u"main.cpp"_s),
	                            text(u"Done."_s)}));

	const QStringList expected{
		u"reasoning:Need to look at main."_s,
		u"markdown:Reading."_s,
		u"code:x@"_s,
		u"tool:bash run ls"_s,
		u"markdown:Done."_s,
	};
	QCOMPARE(render(model), expected);
	QCOMPARE(roleOf(model, 3, ConversationModel::OutputRole).toString(), u"main.cpp"_s);
	QCOMPARE(roleOf(model, 3, ConversationModel::ToolStateRole).toString(), u"done"_s);
	QVERIFY(roleOf(model, 3, ConversationModel::InputJsonRole).toString().contains(u"\"command\": \"ls\""_s));
}

// Only the block receiving content streams; a running tool counts as streaming too.
void TestConversationModel::marksOnlyTheLastBlockStreaming()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	model.setMessage(assistant(u"a1"_s, {reasoning(u"hm"_s, false), text(u"Hello ```"_s)}, false));
	QCOMPARE(streamingRowCount(model), 1);
	QVERIFY(roleOf(model, contentRowCount(model) - 1, ConversationModel::StreamingRole).toBool());

	model.setMessage(assistant(u"a2"_s, {text(u"Running"_s), tool(u"bash"_s, u"x"_s, ToolState::Running)}, false));
	const int tools = contentRowCount(model) - 1;
	QVERIFY(roleOf(model, tools, ConversationModel::StreamingRole).toBool());
	QVERIFY(!roleOf(model, tools - 1, ConversationModel::StreamingRole).toBool());
}

void TestConversationModel::streamsDeltasWithoutReset()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	QSignalSpy resets(&model, &QAbstractItemModel::modelReset);

	model.setMessage(assistant(u"a1"_s, {}, false));
	QVERIFY(model.appendDelta(u"a1"_s, 0, {Delta::Kind::Reasoning, u"Think"_s}));
	QVERIFY(model.appendDelta(u"a1"_s, 0, {Delta::Kind::Reasoning, u"ing"_s}));
	QVERIFY(model.appendDelta(u"a1"_s, 1, {Delta::Kind::Text, u"Hello"_s}));
	QVERIFY(model.appendDelta(u"a1"_s, 1, {Delta::Kind::Text, u" there"_s}));

	QCOMPARE(render(model), (QStringList{u"reasoning:Thinking"_s, u"markdown:Hello there"_s}));
	QCOMPARE(streamingRowCount(model), 1); // the reasoning block ended when the text began
	QCOMPARE(model.partText(u"a1"_s, 1), u"Hello there"_s);
	QCOMPARE(resets.count(), 0);
}

void TestConversationModel::splitsFencesAcrossDeltas()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	model.setMessage(assistant(u"a1"_s, {}, false));
	model.appendDelta(u"a1"_s, 0, {Delta::Kind::Text, u"Try:\n\n``"_s});
	model.appendDelta(u"a1"_s, 0, {Delta::Kind::Text, u"`sh\nls "_s});
	QCOMPARE(roleOf(model, 1, ConversationModel::KindRole).toString(), u"code"_s);
	QCOMPARE(roleOf(model, 1, ConversationModel::FenceClosedRole).toBool(), false);
	model.appendDelta(u"a1"_s, 0, {Delta::Kind::Text, u"-l\n``"_s});
	QCOMPARE(roleOf(model, 1, ConversationModel::FenceClosedRole).toBool(), false);
	model.appendDelta(u"a1"_s, 0, {Delta::Kind::Text, u"`\n\nOk"_s});

	QCOMPARE(render(model), (QStringList{u"markdown:Try:"_s, u"code:ls -l@sh"_s, u"markdown:Ok"_s}));
	QCOMPARE(roleOf(model, 1, ConversationModel::FenceClosedRole).toBool(), true);
	QCOMPARE(model.roleNames().value(ConversationModel::FenceClosedRole), QByteArray("fenceClosed"));
}

// A line that might become a fence is held back while streaming and released at the end.
void TestConversationModel::releasesHeldLineWhenMessageEnds()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	model.setMessage(assistant(u"a1"_s, {}, false));
	model.appendDelta(u"a1"_s, 0, {Delta::Kind::Text, u"Use\n``"_s});
	QCOMPARE(render(model), (QStringList{u"markdown:Use"_s}));

	model.setMessage(assistant(u"a1"_s, {text(u"Use\n``"_s)}, true));
	QCOMPARE(render(model), (QStringList{u"markdown:Use\n``"_s}));
	QCOMPARE(streamingRowCount(model), 0);
}

void TestConversationModel::appendedPartEndsStreamingOfThePartBefore()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	model.setMessage(assistant(u"a1"_s, {text(u"Look\n``"_s)}, false));
	QCOMPARE(render(model), (QStringList{u"markdown:Look"_s}));

	QVERIFY(model.setPart(u"a1"_s, 1, tool(u"bash"_s, u"run"_s, ToolState::Running)));
	QCOMPARE(render(model), (QStringList{u"markdown:Look\n``"_s, u"tool:bash run"_s}));
	QVERIFY(!roleOf(model, 0, ConversationModel::StreamingRole).toBool());
	QVERIFY(roleOf(model, 1, ConversationModel::StreamingRole).toBool());
}

void TestConversationModel::toolStateChangesUpdateTheRow()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(assistant(u"a1"_s, {tool(u"bash"_s, u"run"_s, ToolState::AwaitingPermission)}, false));
	QSignalSpy changed(&model, &QAbstractItemModel::dataChanged);
	QSignalSpy inserted(&model, &QAbstractItemModel::rowsInserted);

	model.setPart(u"a1"_s, 0, tool(u"bash"_s, u"run"_s, ToolState::Error, u"boom"_s));

	QCOMPARE(inserted.count(), 0);
	QCOMPARE(changed.count(), 1);
	const QList<int> roles = changed.first().at(2).value<QList<int>>();
	QVERIFY(roles.contains(ConversationModel::ToolStateRole));
	QVERIFY(roles.contains(ConversationModel::OutputRole));
	QVERIFY(roleOf(model, 0, ConversationModel::FailedRole).toBool());
	QVERIFY(!roleOf(model, 0, ConversationModel::StreamingRole).toBool());
}

void TestConversationModel::streamingToolInputShowsPurposeEarly()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(assistant(u"a1"_s, {}, false));

	model.appendDelta(u"a1"_s, 0, {Delta::Kind::ToolInput, uR"({"purpose": "List fi)"_s});
	QCOMPARE(roleOf(model, 0, ConversationModel::PurposeRole).toString(), u"List fi"_s);
	model.appendDelta(u"a1"_s, 0, {Delta::Kind::ToolInput, uR"(les", "command": "ls"})"_s});
	QCOMPARE(roleOf(model, 0, ConversationModel::PurposeRole).toString(), u"List fi"_s);
	QCOMPARE(roleOf(model, 0, ConversationModel::RawInputRole).toString(), uR"({"purpose": "List files", "command": "ls"})"_s);
	QCOMPARE(roleOf(model, 0, ConversationModel::ToolStateRole).toString(), u"streaming"_s);
}

void TestConversationModel::showsErrorsExceptAbort()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	refgui::proto::Message failed = assistant(u"a1"_s, {text(u"Partial"_s)}, false);
	failed.error = u"provider said no"_s;
	model.setMessage(failed);
	QCOMPARE(render(model), (QStringList{u"markdown:Partial"_s, u"error:provider said no"_s}));
	QCOMPARE(streamingRowCount(model), 0);

	refgui::proto::Message aborted = assistant(u"a2"_s, {text(u"Cut"_s)}, false);
	aborted.error = u"Aborted"_s;
	model.setMessage(aborted);
	QCOMPARE(render(model).last(), u"markdown:Cut"_s);
}

void TestConversationModel::describesUserMessagesBySource()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	refgui::proto::MessageSource peer{.kind = refgui::proto::MessageSource::Kind::Peer, .fromId = u"s2"_s, .fromName = u"helper"_s};
	model.setMessage(user(u"u1"_s, u"from a peer"_s, peer));
	QCOMPARE(roleOf(model, 0, ConversationModel::SourceRole).toString(), u"peer"_s);
	QCOMPARE(roleOf(model, 0, ConversationModel::SenderRole).toString(), u"helper"_s);

	refgui::proto::Message withImage = user(u"u2"_s, u"look"_s);
	withImage.parts.append(refgui::proto::ImagePart{.image = {.mime = u"image/png"_s, .data = {}}, .name = u"shot.png"_s});
	model.setMessage(withImage);
	QCOMPARE(render(model).mid(1), (QStringList{u"user:look"_s, u"image:shot.png"_s}));
	QCOMPARE(roleOf(model, 1, ConversationModel::SourceRole).toString(), u"human"_s);

	// Several text parts form one block.
	refgui::proto::Message split = user(u"u3"_s, u"one"_s);
	split.parts.append(text(u"two"_s));
	model.setMessage(split);
	QCOMPARE(render(model).last(), u"user:one\n\ntwo"_s);
}

void TestConversationModel::opensTurnsOnlyForTurnSources()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	using Kind = refgui::proto::MessageSource::Kind;

	model.setMessage(user(u"u1"_s, u"first"_s));
	model.setMessage(user(u"u2"_s, u"second"_s));
	model.setMessage(user(u"u3"_s, u"shell out"_s, {.kind = Kind::Shell}));
	model.setMessage(user(u"u4"_s, u"reminder"_s, {.kind = Kind::Reminder}));
	model.setMessage(user(u"u5"_s, u"spawned"_s, {.kind = Kind::Spawn}));

	QVERIFY(!roleOf(model, 0, ConversationModel::OpensTurnRole).toBool()); // nothing above it
	QVERIFY(roleOf(model, 1, ConversationModel::OpensTurnRole).toBool());
	QVERIFY(!roleOf(model, 2, ConversationModel::OpensTurnRole).toBool());
	QVERIFY(!roleOf(model, 3, ConversationModel::OpensTurnRole).toBool());
	QVERIFY(roleOf(model, 4, ConversationModel::OpensTurnRole).toBool());
}

void TestConversationModel::removeUpdatesOpensTurn()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(user(u"u1"_s, u"first"_s));
	model.setMessage(user(u"u2"_s, u"second"_s));
	QSignalSpy removed(&model, &QAbstractItemModel::rowsRemoved);
	QSignalSpy changed(&model, &QAbstractItemModel::dataChanged);

	model.removeMessage(u"u1"_s);

	auto opensTurnChanges = [&changed]() {
		QList<QList<QVariant>> matches;
		for(const auto& call : changed)
		{
			const auto roles = call.at(2).value<QList<int>>();
			if(roles.isEmpty() || roles.contains(ConversationModel::OpensTurnRole))
			{
				matches.append(call);
			}
		}
		return matches;
	};
	QCOMPARE(removed.count(), 1);
	QCOMPARE(render(model), (QStringList{u"user:second"_s}));
	QCOMPARE(opensTurnChanges().count(), 1);
	QVERIFY(!roleOf(model, 0, ConversationModel::OpensTurnRole).toBool());
}

void TestConversationModel::prependKeepsRowsBelow()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(user(u"u2"_s, u"newer"_s));
	QSignalSpy inserted(&model, &QAbstractItemModel::rowsInserted);
	QSignalSpy resets(&model, &QAbstractItemModel::modelReset);
	QStringList signalOrder;
	connect(&model, &ConversationModel::aboutToPrependPage, this, [&] { signalOrder.append(u"aboutToPrependPage"_s); });
	connect(&model, &QAbstractItemModel::modelReset, this, [&] { signalOrder.append(u"modelReset"_s); });
	connect(&model, &ConversationModel::prependedPage, this, [&] { signalOrder.append(u"prependedPage"_s); });
	connect(&model, &ConversationModel::windowChanged, this, [&] { signalOrder.append(u"windowChanged"_s); });

	model.prependMessages({user(u"u0"_s, u"oldest"_s), assistant(u"a0"_s, {text(u"old reply"_s)})});

	QCOMPARE(render(model), (QStringList{u"user:oldest"_s, u"markdown:old reply"_s, u"user:newer"_s}));
	QCOMPARE(inserted.count(), 0);
	QCOMPARE(resets.count(), 1);
	QCOMPARE(signalOrder, (QStringList{u"aboutToPrependPage"_s, u"modelReset"_s, u"prependedPage"_s, u"windowChanged"_s}));
	QVERIFY(!roleOf(model, 0, ConversationModel::OpensTurnRole).toBool());
	QVERIFY(roleOf(model, 2, ConversationModel::OpensTurnRole).toBool());
	QCOMPARE(model.seqForRow(0), 0);
	QCOMPARE(model.seqForRow(4), 2);
}

void TestConversationModel::resetReplacesEverything()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(user(u"u1"_s, u"old"_s));
	QSignalSpy resets(&model, &QAbstractItemModel::modelReset);

	model.reset({user(u"u9"_s, u"new"_s), assistant(u"a9"_s, {text(u"reply"_s)})});

	QCOMPARE(resets.count(), 1);
	QCOMPARE(render(model), (QStringList{u"user:new"_s, u"markdown:reply"_s}));
	QCOMPARE(model.partCount(u"u1"_s), -1);
}

void TestConversationModel::replacingHistoryTouchesOnlyWhatChanged()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.reset({user(u"u1"_s, u"one"_s), assistant(u"a1"_s, {text(u"first"_s)}), user(u"u2"_s, u"two"_s), assistant(u"a2"_s, {text(u"second"_s)})});
	QSignalSpy resets(&model, &QAbstractItemModel::modelReset);
	QSignalSpy removed(&model, &QAbstractItemModel::rowsRemoved);
	QSignalSpy inserted(&model, &QAbstractItemModel::rowsInserted);
	const int rowsBefore = model.rowCount();

	model.replaceHistory({user(u"u1"_s, u"one"_s), assistant(u"a1"_s, {text(u"first"_s)}), user(u"u3"_s, u"three"_s)});

	QCOMPARE(resets.count(), 0);
	QCOMPARE(removed.count(), 1);
	QCOMPARE(removed.first().at(1).toInt(), 4); // u1 and a1 with their meta lines stay
	QCOMPARE(removed.first().at(2).toInt(), rowsBefore - 1);
	QCOMPARE(inserted.count(), 1);
	QCOMPARE(inserted.first().at(1).toInt(), 4);
	QCOMPARE(render(model).mid(0, 2), (QStringList{u"user:one"_s, u"markdown:first"_s}));
	QCOMPARE(render(model).last(), u"user:three"_s);
	QCOMPARE(model.partCount(u"a2"_s), -1);
	QCOMPARE(model.partCount(u"a1"_s), 1);
}

void TestConversationModel::replacingHistoryWithTheSameLeavesTheRows()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	const QList<refgui::proto::Message> history{user(u"u1"_s, u"one"_s), assistant(u"a1"_s, {text(u"first"_s)})};
	model.reset(history);
	QSignalSpy rowChanges(&model, &QAbstractItemModel::rowsRemoved);
	QSignalSpy rowAdditions(&model, &QAbstractItemModel::rowsInserted);

	model.replaceHistory(history);

	QCOMPARE(rowChanges.count(), 0);
	QCOMPARE(rowAdditions.count(), 0);
	model.replaceHistory({});
	QCOMPARE(model.rowCount(), 0);
	QCOMPARE(rowChanges.count(), 1);
}

void TestConversationModel::ignoresUnknownMessages()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	QVERIFY(!model.appendDelta(u"nope"_s, 0, {Delta::Kind::Text, u"x"_s}));
	QVERIFY(!model.setPart(u"nope"_s, 0, text(u"x"_s)));
	model.removeMessage(u"nope"_s);
	QCOMPARE(model.rowCount(), 0);
}

// Replacing a message with a longer version only inserts at the end.
void TestConversationModel::replacingAMessageKeepsRowIdentity()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(user(u"u1"_s, u"go"_s));
	model.setMessage(assistant(u"a1"_s, {text(u"First."_s)}, false));
	QSignalSpy inserted(&model, &QAbstractItemModel::rowsInserted);
	QSignalSpy removed(&model, &QAbstractItemModel::rowsRemoved);
	QSignalSpy resets(&model, &QAbstractItemModel::modelReset);

	model.setMessage(assistant(u"a1"_s, {text(u"First."_s), tool(u"bash"_s, u"run"_s, ToolState::Running)}, false));

	QCOMPARE(inserted.count(), 1);
	QCOMPARE(inserted.first().at(1).toInt(), 3); // between the text and the meta line, after the user's two rows
	QCOMPARE(removed.count(), 0);
	QCOMPARE(resets.count(), 0);
	QCOMPARE(render(model), (QStringList{u"user:go"_s, u"markdown:First."_s, u"tool:bash run"_s}));
}

namespace
{

int rowOfKind(const ConversationModel& model, const QString& kind, int nth = 0)
{
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == kind && nth-- == 0)
		{
			return row;
		}
	}
	return -1;
}

} // namespace

void TestConversationModel::everyMessageEndsWithAMetaLine()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	refgui::proto::Message reply = assistant(u"a1"_s, {text(u"Hi"_s)});
	reply.agent = u"build"_s;
	reply.model = refgui::proto::ModelRef{.provider = u"p"_s, .model = u"m1"_s, .variant = u"high"_s};
	reply.usage = refgui::proto::Usage{.input = 10, .output = 5, .cacheRead = 100, .cacheWrite = 1};
	model.setMessage(user(u"u1"_s, u"go"_s));
	model.setMessage(reply);

	QCOMPARE(model.rowCount(), 4);
	const int userMeta = rowOfKind(model, kindName(Block::Kind::Meta), 0);
	const int replyMeta = rowOfKind(model, kindName(Block::Kind::Meta), 1);
	QCOMPARE(userMeta, 1);
	QCOMPARE(replyMeta, 3);
	QVERIFY(model.index(userMeta).data(ConversationModel::HumanRole).toBool());
	QVERIFY(!model.index(replyMeta).data(ConversationModel::HumanRole).toBool());
	QCOMPARE(model.index(replyMeta).data(ConversationModel::AgentRole).toString(), u"build"_s);
	QCOMPARE(model.index(replyMeta).data(ConversationModel::ModelIdRole).toString(), u"p/m1"_s);
	QCOMPARE(model.index(replyMeta).data(ConversationModel::VariantRole).toString(), u"high"_s);
	QCOMPARE(model.index(replyMeta).data(ConversationModel::TokensInRole).toULongLong(), 111ULL);
	QCOMPARE(model.index(replyMeta).data(ConversationModel::TokensOutRole).toULongLong(), 5ULL);
	QCOMPARE(model.index(0).data(ConversationModel::TimeRole).toLongLong(), StartTime);
	QCOMPARE(model.index(userMeta).data(ConversationModel::TimeRole).toLongLong(), StartTime);
	QCOMPARE(model.index(replyMeta).data(ConversationModel::TimeRole).toLongLong(), StartTime);
	QCOMPARE(model.index(replyMeta).data(ConversationModel::TimeEndRole).toLongLong(), 2LL);

	refgui::proto::Message stopped = assistant(u"a2"_s, {}, false);
	stopped.error = u"Aborted"_s;
	model.setMessage(stopped);
	const int stoppedMeta = rowOfKind(model, kindName(Block::Kind::Meta), 2);
	QVERIFY(model.index(stoppedMeta).data(ConversationModel::InterruptedRole).toBool());
	QVERIFY(!model.index(stoppedMeta).data(ConversationModel::ErroredRole).toBool());
	QCOMPARE(rowOfKind(model, u"error"_s), -1);
}

void TestConversationModel::formatsMetaModelIdWithOptionalProvider()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	auto replyWithModel = [](const QString& id, const QString& provider, const QString& modelId) {
		refgui::proto::Message reply = assistant(id, {text(u"ok"_s)});
		reply.model = refgui::proto::ModelRef{.provider = provider, .model = modelId};
		return reply;
	};

	model.setMessage(replyWithModel(u"a1"_s, {}, u"local-m"_s));
	model.setMessage(replyWithModel(u"a2"_s, u"openrouter"_s, u"anthropic/claude-sonnet-4"_s));
	model.setMessage(replyWithModel(u"a3"_s, u"p"_s, {}));

	const int meta0 = rowOfKind(model, kindName(Block::Kind::Meta), 0);
	const int meta1 = rowOfKind(model, kindName(Block::Kind::Meta), 1);
	const int meta2 = rowOfKind(model, kindName(Block::Kind::Meta), 2);
	QCOMPARE(model.index(meta0).data(ConversationModel::ModelIdRole).toString(), u"local-m"_s);
	QCOMPARE(model.index(meta1).data(ConversationModel::ModelIdRole).toString(), u"openrouter/anthropic/claude-sonnet-4"_s);
	QCOMPARE(model.index(meta2).data(ConversationModel::ModelIdRole).toString(), QString());
}

void TestConversationModel::marksMessagesBeforeTheLastCompaction()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(user(u"u1"_s, u"old"_s));
	model.setMessage(assistant(u"a1"_s, {text(u"old reply"_s)}));
	QVERIFY(!roleOf(model, 0, ConversationModel::StaleRole).toBool());

	model.setMessage(user(u"c1"_s, u"summary"_s, {.kind = refgui::proto::MessageSource::Kind::Compaction}));
	model.setMessage(user(u"u2"_s, u"new"_s));

	QCOMPARE(render(model), (QStringList{u"user:old"_s, u"markdown:old reply"_s, u"user:summary"_s, u"user:new"_s}));
	QVERIFY(roleOf(model, 0, ConversationModel::StaleRole).toBool());
	QVERIFY(roleOf(model, 1, ConversationModel::StaleRole).toBool());
	QVERIFY(!roleOf(model, 2, ConversationModel::StaleRole).toBool());
	QVERIFY(roleOf(model, 2, ConversationModel::ContextStartRole).toBool());
	QVERIFY(!roleOf(model, 3, ConversationModel::StaleRole).toBool());
	QCOMPARE(rowOfKind(model, kindName(Block::Kind::Meta), 2), 6); // the summary has no meta line: its divider says it all
	QVERIFY(model.index(0).data(ConversationModel::StaleRole).toBool());

	model.removeMessage(u"c1"_s);
	QVERIFY(!roleOf(model, 0, ConversationModel::StaleRole).toBool());
}

void TestConversationModel::keepsTheTailErrorLast()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(user(u"u1"_s, u"go"_s));
	model.setTailError(u"offline"_s);
	QCOMPARE(model.rowCount(), 3);
	QCOMPARE(model.index(2).data(ConversationModel::KindRole).toString(), u"error"_s);

	model.setMessage(assistant(u"a1"_s, {text(u"Hi"_s)}));
	QCOMPARE(model.rowCount(), 5);
	QCOMPARE(model.index(4).data(ConversationModel::ContentRole).toString(), u"offline"_s);
	QCOMPARE(model.index(2).data(ConversationModel::KindRole).toString(), u"markdown"_s);

	model.setTailError(u"still offline"_s);
	QCOMPARE(model.index(4).data(ConversationModel::ContentRole).toString(), u"still offline"_s);
	model.setTailError({});
	QCOMPARE(model.rowCount(), 4);
}

// The last message shows its own error, so the same text at the end would say it twice.
void TestConversationModel::hidesTheTailErrorTheLastMessageShows()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(user(u"u1"_s, u"go"_s));
	model.setTailError(u"Rate limited"_s);
	QCOMPARE(model.rowCount(), 3);

	refgui::proto::Message failed = assistant(u"a1"_s, {}, false);
	failed.error = u"Rate limited"_s;
	model.setMessage(failed);
	QCOMPARE(model.rowCount(), 4); // the message's own error block and meta line, no tail
	QCOMPARE(rowOfKind(model, u"error"_s), 2);
	QCOMPARE(model.index(model.rowCount() - 1).data(ConversationModel::KindRole).toString(), kindName(Block::Kind::Meta));

	model.setTailError(u"Another"_s);
	QCOMPARE(model.rowCount(), 5);
	model.removeMessage(u"a1"_s);
	QCOMPARE(model.rowCount(), 3);
}

void TestConversationModel::togglesFoldingAgainstTheDefault()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(assistant(u"a1"_s, {reasoning(u"hm"_s), tool(u"bash"_s, u"x"_s, ToolState::Done)}));
	QVERIFY(!roleOf(model, 0, ConversationModel::ExpandedRole).toBool());
	QVERIFY(!roleOf(model, 1, ConversationModel::ExpandedRole).toBool());

	model.toggleExpanded(0);
	QVERIFY(roleOf(model, 0, ConversationModel::ExpandedRole).toBool());
	QVERIFY(!roleOf(model, 1, ConversationModel::ExpandedRole).toBool());

	model.setDefaultExpansion(false, true); // "show tools" also forgets the single flips
	QVERIFY(!roleOf(model, 0, ConversationModel::ExpandedRole).toBool());
	QVERIFY(roleOf(model, 1, ConversationModel::ExpandedRole).toBool());
	model.toggleExpanded(1);
	QVERIFY(!roleOf(model, 1, ConversationModel::ExpandedRole).toBool());

	// A flip stays with the part when the message is replaced.
	model.setMessage(assistant(u"a1"_s, {reasoning(u"hmm"_s), tool(u"bash"_s, u"x"_s, ToolState::Done)}));
	QVERIFY(!roleOf(model, 1, ConversationModel::ExpandedRole).toBool());

	// Ctrl+Shift+R (setDefaultExpansion(true, ...)) expands finished reasoning rows,
	// and manually collapsing a streaming reasoning row stays collapsed after stream end.
	model.setDefaultExpansion(true, false);
	QVERIFY(roleOf(model, 0, ConversationModel::ExpandedRole).toBool());
	model.setDefaultExpansion(false, false);
	QVERIFY(!roleOf(model, 0, ConversationModel::ExpandedRole).toBool());

	model.setMessage(assistant(u"a2"_s, {reasoning(u"live"_s, false)}, false));
	const int liveModelRow = model.rowCount() - 2; // before a2's meta row
	QVERIFY(model.index(liveModelRow).data(ConversationModel::ExpandedRole).toBool());
	model.toggleExpanded(liveModelRow);
	QVERIFY(!model.index(liveModelRow).data(ConversationModel::ExpandedRole).toBool());
	model.setPart(u"a2"_s, 0, reasoning(u"done"_s, true));
	QVERIFY(!model.index(liveModelRow).data(ConversationModel::ExpandedRole).toBool());
}

void TestConversationModel::carriesToolMetaAndImages()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	refgui::proto::ToolPart running{.callId = u"c1"_s, .name = u"bash"_s, .state = ToolState::Running, .time = 5};
	running.meta = QJsonObject{{u"live_output"_s, u"tail"_s}, {u"exit_code"_s, 0}};
	running.runAt = 99;
	refgui::proto::ToolPart finished = running;
	finished.state = ToolState::Done;
	finished.timeEnd = 8;
	finished.images = {refgui::proto::ImageData{.mime = u"image/png"_s, .data = {}, .id = u"a1:0:0"_s, .size = 12}};

	model.setMessage(assistant(u"a1"_s, {running}, false));
	QCOMPARE(roleOf(model, 0, ConversationModel::LiveOutputRole).toString(), u"tail"_s);
	QVERIFY(!roleOf(model, 0, ConversationModel::MetaRole).toMap().contains(u"live_output"_s));
	QCOMPARE(roleOf(model, 0, ConversationModel::RunAtRole).toLongLong(), 99LL);

	model.setMessage(assistant(u"a1"_s, {finished}, false));
	QCOMPARE(roleOf(model, 0, ConversationModel::TimeEndRole).toLongLong(), 8LL);
	const QVariantList images = roleOf(model, 0, ConversationModel::ImagesRole).toList();
	QCOMPARE(images.size(), 1);
	QCOMPARE(images.first().toMap().value(u"id"_s).toString(), u"a1:0:0"_s);
	QCOMPARE(images.first().toMap().value(u"size"_s).toLongLong(), 12LL);
}

void TestConversationModel::summarisesWhatToolsAskOfTheUser()
{
	ConversationModel model;
	QSignalSpy changed(&model, &ConversationModel::toolSummaryChanged);
	const auto call = [](const QString& id, ToolState state) {
		return refgui::proto::ToolPart{.callId = id, .name = u"bash"_s, .state = state};
	};

	model.setMessage(assistant(u"a1"_s, {call(u"c1"_s, ToolState::AwaitingPermission), call(u"c2"_s, ToolState::AwaitingPermission), call(u"c3"_s, ToolState::Delayed)}, false));
	QCOMPARE(model.toolSummary().awaitingPermission, 2);
	QCOMPARE(model.toolSummary().oldestAwaitingCallId, u"c1"_s);
	QVERIFY(model.toolSummary().lastToolDelayed);
	QCOMPARE(model.toolSummary().lastDelayedCallId, u"c3"_s);
	QVERIFY(changed.count() >= 1);

	model.setPart(u"a1"_s, 0, call(u"c1"_s, ToolState::Running));
	QCOMPARE(model.toolSummary().awaitingPermission, 1);
	QCOMPARE(model.toolSummary().oldestAwaitingCallId, u"c2"_s);

	model.setPart(u"a1"_s, 2, call(u"c3"_s, ToolState::Running));
	QVERIFY(!model.toolSummary().lastToolDelayed);
	QVERIFY(model.toolSummary().lastDelayedCallId.isEmpty());

	model.reset({});
	QCOMPARE(model.toolSummary().awaitingPermission, 0);
	QVERIFY(model.toolSummary().oldestAwaitingCallId.isEmpty());
	QVERIFY(model.toolSummary().lastDelayedCallId.isEmpty());
}

void TestConversationModel::givesMarkdownSourceRaw()
{
	ConversationModel model;
	model.setMessage(assistant(u"a1"_s, {text(u"look ![x](http://example.com/a.png) <img src=y>"_s), reasoning(u"![r](http://example.com/r.png)"_s)}));
	QCOMPARE(roleOf(model, 0, ConversationModel::ContentRole).toString(), u"look ![x](http://example.com/a.png) <img src=y>"_s);
	QCOMPARE(roleOf(model, 1, ConversationModel::ContentRole).toString(), u"![r](http://example.com/r.png)"_s);
	// What the user typed is plain text and stays as it is.
	model.setMessage(user(u"u1"_s, u"![x](y)"_s));
	QCOMPARE(roleOf(model, 2, ConversationModel::ContentRole).toString(), u"![x](y)"_s);
}

void TestConversationModel::givesMessageTexts()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	QVERIFY(model.lastReplyId().isEmpty());
	model.setMessage(user(u"u1"_s, u"go"_s));
	model.setMessage(assistant(u"a1"_s, {text(u"one"_s), tool(u"bash"_s, u"x"_s, ToolState::Done), text(u"two"_s)}));
	model.setMessage(assistant(u"a2"_s, {tool(u"bash"_s, u"y"_s, ToolState::Done)}));

	QCOMPARE(model.messageText(u"a1"_s), u"one\n\ntwo"_s);
	QCOMPARE(model.lastReplyId(), u"a1"_s);
	QCOMPARE(model.firstMessageId(), u"u1"_s);
	QVERIFY(!model.messageText(u"nope"_s));
}
void TestConversationModel::exposesEditWarningsFromFixture()
{
	const QString path = QStringLiteral(REF_FIXTURES_DIR) + u"/part/tool_done_edit_warnings.json"_s;
	QFile file(path);
	QVERIFY2(file.open(QIODevice::ReadOnly), qPrintable(path));
	const QJsonObject partJson = QJsonDocument::fromJson(file.readAll()).object();
	const auto part = refgui::proto::parsePart(partJson);
	QVERIFY(part);

	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessage(assistant(u"a1"_s, {*part}));
	QCOMPARE(roleOf(model, 0, ConversationModel::WarningsRole).toStringList(),
	         (QStringList{u"Recovered: file changed since read; line numbers remapped."_s}));
}

void TestConversationModel::attachesAndClearsPermissionPreview()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	const refgui::proto::ToolPart call{.callId = u"c1"_s, .name = u"edit"_s, .state = ToolState::AwaitingPermission};
	model.setMessage(assistant(u"a1"_s, {call}, false));
	QVERIFY(roleOf(model, 0, ConversationModel::PermissionPreviewRole).toMap().isEmpty());
	const refgui::proto::PermissionRequest request{
		.sessionId = u"s1"_s,
		.messageId = u"a1"_s,
		.callId = u"c1"_s,
		.tool = u"edit"_s,
		.purpose = {},
		.input = {},
		.time = 1,
		.preview = refgui::proto::EditPreview{.diff = u"+a\n-b\n"_s, .added = 1, .removed = 1, .truncated = true},
	};
	model.setPermission(request);
	const QVariantMap preview = roleOf(model, 0, ConversationModel::PermissionPreviewRole).toMap();
	QCOMPARE(preview.value(u"diff"_s).toString(), u"+a\n-b\n"_s);
	QCOMPARE(preview.value(u"added"_s).toUInt(), 1U);
	QCOMPARE(preview.value(u"removed"_s).toUInt(), 1U);
	QVERIFY(preview.value(u"truncated"_s).toBool());

	model.resolvePermission(u"c1"_s);
	QVERIFY(roleOf(model, 0, ConversationModel::PermissionPreviewRole).toMap().isEmpty());
}

void TestConversationModel::splitsMarkdownTablesAndStreamsRows()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	model.setMessage(assistant(u"a1"_s, {text(u"Intro:\n\n| Name | Role | Score |\n| :--- | :---: | ---: |\n| Alice | **Dev** | 10 |\n| Bob | ![x](http://example.com/a.png) | `a | b` |\n\nOutro"_s)}));
	QCOMPARE(render(model).size(), 3);
	QCOMPARE(roleOf(model, 0, ConversationModel::KindRole).toString(), u"markdown"_s);
	QCOMPARE(roleOf(model, 0, ConversationModel::ContentRole).toString(), u"Intro:"_s);
	QCOMPARE(roleOf(model, 1, ConversationModel::KindRole).toString(), u"table"_s);
	QCOMPARE(roleOf(model, 1, ConversationModel::TableHeadersRole).toStringList(), (QStringList{u"Name"_s, u"Role"_s, u"Score"_s}));
	QCOMPARE(roleOf(model, 1, ConversationModel::TableAlignmentsRole).toStringList(), (QStringList{u"left"_s, u"center"_s, u"right"_s}));
	const QVariantList rows = roleOf(model, 1, ConversationModel::TableRowsRole).toList();
	QCOMPARE(rows.size(), 2);
	QCOMPARE(rows.at(0).toStringList(), (QStringList{u"Alice"_s, u"**Dev**"_s, u"10"_s}));
	QCOMPARE(rows.at(1).toStringList(), (QStringList{u"Bob"_s, u"![x](http://example.com/a.png)"_s, u"`a | b`"_s}));
	QCOMPARE(roleOf(model, 2, ConversationModel::KindRole).toString(), u"markdown"_s);
	QCOMPARE(roleOf(model, 2, ConversationModel::ContentRole).toString(), u"Outro"_s);

	// Streaming a table row by row without leading pipe header.
	model.setMessage(assistant(u"a2"_s, {}, false));
	model.appendDelta(u"a2"_s, 0, {Delta::Kind::Text, u"Before\n\nCol1 | Col2\n"_s});
	model.appendDelta(u"a2"_s, 0, {Delta::Kind::Text, u"--- | ---:\n"_s});
	const int baseRow = contentRowCount(model) - 1;
	QCOMPARE(roleOf(model, baseRow - 1, ConversationModel::KindRole).toString(), u"markdown"_s);
	QCOMPARE(roleOf(model, baseRow - 1, ConversationModel::ContentRole).toString(), u"Before"_s);
	QCOMPARE(roleOf(model, baseRow, ConversationModel::KindRole).toString(), u"table"_s);
	QCOMPARE(roleOf(model, baseRow, ConversationModel::TableHeadersRole).toStringList(), (QStringList{u"Col1"_s, u"Col2"_s}));
	QCOMPARE(roleOf(model, baseRow, ConversationModel::TableAlignmentsRole).toStringList(), (QStringList{u"left"_s, u"right"_s}));
	QVERIFY(roleOf(model, baseRow, ConversationModel::StreamingRole).toBool());
	model.appendDelta(u"a2"_s, 0, {Delta::Kind::Text, u"v1 | v2\n"_s});
	QCOMPARE(roleOf(model, baseRow, ConversationModel::TableRowsRole).toList().size(), 1);
	model.appendDelta(u"a2"_s, 0, {Delta::Kind::Text, u"```cpp\nint x = 0;\n```"_s});
	QVERIFY(!roleOf(model, baseRow, ConversationModel::StreamingRole).toBool());
	QCOMPARE(roleOf(model, baseRow + 1, ConversationModel::KindRole).toString(), u"code"_s);
}

void TestConversationModel::slidingWindowResetAndSeqLookup()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	constexpr int Total = 250;
	constexpr int StartSeq = 150;
	QList<refgui::proto::Message> tail;
	for(int i = StartSeq; i < Total; ++i)
	{
		const QString id = u"m_%1"_s.arg(i);
		tail.append(i % 2 == 0 ? user(id, u"hello %1"_s.arg(i)) : assistant(id, {text(u"reply %1"_s.arg(i))}));
	}

	model.reset(tail, Total, StartSeq);
	QCOMPARE(model.loadedStart(), quint64(StartSeq));
	QCOMPARE(model.loadedEnd(), quint64(Total));
	QCOMPARE(model.totalMessages(), quint64(Total));
	QCOMPARE(model.messageCount(), 100);
	QCOMPARE(model.index(0).data(ConversationModel::KindRole).toString(), u"user"_s);
	QCOMPARE(model.index(0).data(ConversationModel::SeqRole).toULongLong(), quint64(StartSeq));
	QCOMPARE(model.firstRowForSeq(149ULL), -1);
	QCOMPARE(model.rowCountForSeq(149ULL), 0);
	QCOMPARE(model.firstRowForSeq(150ULL), 0);
	QCOMPARE(model.rowCountForSeq(150ULL), 2);
	QCOMPARE(model.seqForRow(0), 150);
	QCOMPARE(model.seqForRow(1), 150);
	QCOMPARE(model.seqForRow(2), 151);

	model.setTailError(u"boom"_s);
	QCOMPARE(model.seqForRow(model.rowCount() - 1), -1);
}

void TestConversationModel::prependAndAppendWithHysteresisEviction()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessageWindowSize(50); // pageSize=50, maxResident=100
	QCOMPARE(model.pageSize(), 50);
	QCOMPARE(model.maxResident(), 100);

	auto makeBatch = [](int start, int end) {
		QList<refgui::proto::Message> batch;
		batch.reserve(end - start);
		for(int i = start; i < end; ++i)
		{
			const QString id = u"m_%1"_s.arg(i);
			batch.append(i % 2 == 0 ? user(id, u"hi %1"_s.arg(i)) : assistant(id, {text(u"ok %1"_s.arg(i))}));
		}
		return batch;
	};

	constexpr int Total = 200;
	model.reset(makeBatch(150, 200), Total, 150);
	QCOMPARE(model.messageCount(), 50);

	// Prepending 50 messages gives 100 <= maxResident(100): zero eviction (hysteresis buffer).
	QSignalSpy evictedSpy(&model, &ConversationModel::messagesEvicted);
	QVERIFY(model.prependPage(makeBatch(100, 150), 100).isEmpty());
	QCOMPARE(model.loadedStart(), quint64(100));
	QCOMPARE(model.loadedEnd(), quint64(200));
	QCOMPARE(model.messageCount(), 100);
	QCOMPARE(evictedSpy.count(), 0);

	// Prepending another 50 messages reaches 150 > maxResident(100): trims 50 from tail [150, 200).
	const QStringList tailEvicted = model.prependPage(makeBatch(50, 100), 50);
	QCOMPARE(tailEvicted.size(), 50);
	QCOMPARE(tailEvicted.first(), u"m_199"_s);
	QCOMPARE(model.loadedStart(), quint64(50));
	QCOMPARE(model.loadedEnd(), quint64(150));
	QCOMPARE(model.messageCount(), 100);
	QCOMPARE(model.totalMessages(), quint64(Total));
	QCOMPARE(evictedSpy.count(), 1);

	// Appending 50 messages [150, 200) reaches 150 > maxResident(100): trims 50 from head [50, 100).
	const QStringList headEvicted = model.appendPage(makeBatch(150, 200), 150);
	QCOMPARE(headEvicted.size(), 50);
	QCOMPARE(headEvicted.first(), u"m_50"_s);
	QCOMPARE(model.loadedStart(), quint64(100));
	QCOMPARE(model.loadedEnd(), quint64(200));
	QCOMPARE(model.messageCount(), 100);
	QCOMPARE(evictedSpy.count(), 2);
	QCOMPARE(model.index(0).data(ConversationModel::SeqRole).toULongLong(), quint64(100));
	QVERIFY(!model.index(0).data(ConversationModel::OpensTurnRole).toBool());

	// trimToTail keeps 1 page (50) at tail.
	const QStringList detachedEvicted = model.trimToTail();
	QCOMPARE(detachedEvicted.size(), 50);
	QCOMPARE(model.loadedStart(), quint64(150));
	QCOMPARE(model.loadedEnd(), quint64(200));
	QCOMPARE(model.messageCount(), 50);
}

void TestConversationModel::configurableWindowAndUnlimitedBehavior()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	QCOMPARE(model.messageWindowSize(), ConversationModel::DefaultWindowSize);
	QCOMPARE(model.DefaultWindowSize, 50);
	QVERIFY(!model.isWindowUnlimited());
	QCOMPARE(model.pageSize(), 50);
	QCOMPARE(model.maxResident(), 100);

	model.setMessageWindowSize(200);
	QCOMPARE(model.pageSize(), 200);
	QCOMPARE(model.maxResident(), 400);

	model.setMessageWindowSize(2500);
	QCOMPARE(model.pageSize(), ConversationModel::MaxServerPageSize);
	QCOMPARE(model.maxResident(), 5000);

	model.setMessageWindowSize(-10);
	QCOMPARE(model.messageWindowSize(), 0);
	QVERIFY(model.isWindowUnlimited());
	QCOMPARE(model.pageSize(), ConversationModel::UnlimitedPageSize);
	QCOMPARE(model.maxResident(), 0);

	auto makeBatch = [](int start, int end) {
		QList<refgui::proto::Message> batch;
		for(int i = start; i < end; ++i)
		{
			const QString id = u"m_%1"_s.arg(i);
			batch.append(i % 2 == 0 ? user(id, u"hi"_s) : assistant(id, {text(u"ok"_s)}));
		}
		return batch;
	};
	model.reset(makeBatch(100, 250), 250, 100);
	QVERIFY(model.prependPage(makeBatch(0, 100), 0).isEmpty());
	QCOMPARE(model.messageCount(), 250);
	QVERIFY(model.trimToTail().isEmpty());
	QCOMPARE(model.messageCount(), 250);
}

void TestConversationModel::trimSignalsAndUnendedExemption()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessageWindowSize(1); // pageSize=1, maxResident=2
	const refgui::proto::Message multi = assistant(
		u"a2"_s,
		{reasoning(u"Thinking"_s), text(u"Intro\n\n```cpp\nint x = 1;\n```\n\nOutro"_s)});
	model.reset({user(u"u1"_s, u"go"_s), multi}, 2, 0);

	QStringList signalOrder;
	connect(&model, &ConversationModel::aboutToTrimHead, this, [&] { signalOrder.append(u"aboutToTrimHead"_s); });
	connect(&model, &ConversationModel::rowsRemoved, this, [&] { signalOrder.append(u"rowsRemoved"_s); });
	connect(&model, &ConversationModel::trimmedHead, this, [&] { signalOrder.append(u"trimmedHead"_s); });
	connect(&model, &ConversationModel::messagesEvicted, this, [&] { signalOrder.append(u"messagesEvicted"_s); });
	connect(&model, &ConversationModel::windowChanged, this, [&] { signalOrder.append(u"windowChanged"_s); });

	QCOMPARE(model.trimToTail(1), QStringList{u"u1"_s});
	QCOMPARE(signalOrder, (QStringList{u"aboutToTrimHead"_s, u"rowsRemoved"_s, u"trimmedHead"_s, u"messagesEvicted"_s, u"windowChanged"_s}));
	QCOMPARE(model.loadedStart(), quint64(1));
	QCOMPARE(model.firstRowForSeq(1ULL), 0);
	QCOMPARE(model.rowCountForSeq(1ULL), 5);
	QCOMPARE(model.seqForRow(4), 1);

	// Unended (streaming) message at tail is never evicted by prependPage tail trim.
	model.setMessage(assistant(u"a3"_s, {text(u"streaming"_s)}, false));
	const QStringList evicted = model.prependPage({user(u"u0"_s, u"first"_s)}, 0);
	QVERIFY(evicted.isEmpty());
	QVERIFY(model.containsMessage(u"a3"_s));
}

void TestConversationModel::marksEarlierWindowStaleWhenLastCompactionSeqIsOutsideWindow()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	auto makeBatch = [](int start, int end) {
		QList<refgui::proto::Message> batch;
		for(int i = start; i < end; ++i)
		{
			batch.append(user(u"m_%1"_s.arg(i), u"msg %1"_s.arg(i)));
		}
		return batch;
	};

	// Server provides lastCompactionSeq beyond the currently loaded older window [0, 10).
	model.reset(makeBatch(0, 10), 30, 0, quint64(20));
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(20));
	for(int row = 0; row < contentRowCount(model); ++row)
	{
		QVERIFY(roleOf(model, row, ConversationModel::StaleRole).toBool());
		QVERIFY(!roleOf(model, row, ConversationModel::ContextStartRole).toBool());
	}

	// replaceHistory with an off-window lastCompactionSeq also marks older messages stale.
	model.replaceHistory(makeBatch(5, 15), 30, 5, quint64(20));
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(20));
	for(int row = 0; row < contentRowCount(model); ++row)
	{
		QVERIFY(roleOf(model, row, ConversationModel::StaleRole).toBool());
		QVERIFY(!roleOf(model, row, ConversationModel::ContextStartRole).toBool());
	}

	// Messages at or after lastCompactionSeq are not stale.
	model.reset(makeBatch(21, 30), 30, 21, quint64(20));
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(20));
	for(int row = 0; row < contentRowCount(model); ++row)
	{
		QVERIFY(!roleOf(model, row, ConversationModel::StaleRole).toBool());
		QVERIFY(!roleOf(model, row, ConversationModel::ContextStartRole).toBool());
	}

	// Removing an earlier message decrements lastCompactionSeq; removing the compaction itself rescans.
	model.reset({user(u"u0"_s, u"zero"_s),
	             user(u"c1"_s, u"sum1"_s, {.kind = refgui::proto::MessageSource::Kind::Compaction}),
	             user(u"u2"_s, u"two"_s),
	             user(u"c3"_s, u"sum2"_s, {.kind = refgui::proto::MessageSource::Kind::Compaction}),
	             user(u"u4"_s, u"four"_s)},
	            5,
	            0);
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(3));
	model.removeMessage(u"u0"_s);
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(2));
	QVERIFY(roleOf(model, 0, ConversationModel::StaleRole).toBool());
	QVERIFY(roleOf(model, 1, ConversationModel::StaleRole).toBool());
	QVERIFY(!roleOf(model, 2, ConversationModel::StaleRole).toBool());
	QVERIFY(roleOf(model, 2, ConversationModel::ContextStartRole).toBool());

	model.removeMessage(u"c3"_s);
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(0));
	QVERIFY(!roleOf(model, 0, ConversationModel::StaleRole).toBool());
	QVERIFY(!roleOf(model, 0, ConversationModel::ContextStartRole).toBool());
	QVERIFY(!roleOf(model, 1, ConversationModel::StaleRole).toBool());
}

void TestConversationModel::preservesLastCompactionSeqAcrossEvictionAndFallbackScan()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	model.setMessageWindowSize(2); // pageSize=2, maxResident=4

	// Legacy backend does not send lastCompactionSeq: starts as nullopt.
	model.reset({user(u"u4"_s, u"four"_s), user(u"u5"_s, u"five"_s)}, 6, 4);
	QVERIFY(!model.lastCompactionSeq().has_value());

	// Client learns compaction seq from live message.
	model.setMessage(user(u"c6"_s, u"summary"_s, {.kind = refgui::proto::MessageSource::Kind::Compaction}));
	model.setMessage(user(u"u7"_s, u"seven"_s));
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(6));
	QVERIFY(roleOf(model, 0, ConversationModel::StaleRole).toBool());
	QVERIFY(roleOf(model, 1, ConversationModel::StaleRole).toBool());
	QVERIFY(roleOf(model, 2, ConversationModel::ContextStartRole).toBool());

	// Prepending older pages evicts the tail [6, 8) including c6, but lastCompactionSeq stays 6.
	const QStringList tailEvicted = model.prependPage({user(u"u2"_s, u"two"_s), user(u"u3"_s, u"three"_s)}, 2);
	QCOMPARE(tailEvicted.size(), 2);
	QVERIFY(!model.containsMessage(u"c6"_s));
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(6));
	for(int row = 0; row < contentRowCount(model); ++row)
	{
		QVERIFY(roleOf(model, row, ConversationModel::StaleRole).toBool());
	}

	// Prepending [0, 2) keeps all messages stale and retains lastCompactionSeq.
	model.prependPage({user(u"u0"_s, u"zero"_s), user(u"u1"_s, u"one"_s)}, 0);
	QCOMPARE(model.loadedStart(), quint64(0));
	QCOMPARE(model.loadedEnd(), quint64(4));
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(6));
	for(int row = 0; row < contentRowCount(model); ++row)
	{
		QVERIFY(roleOf(model, row, ConversationModel::StaleRole).toBool());
	}

	// Appending [4, 6) and trimming to tail never clears lastCompactionSeq.
	model.appendPage({user(u"u4"_s, u"four"_s), user(u"u5"_s, u"five"_s)}, 4);
	model.trimToTail(2);
	QCOMPARE(model.loadedStart(), quint64(4));
	QCOMPARE(model.loadedEnd(), quint64(6));
	QVERIFY(model.lastCompactionSeq().has_value());
	QCOMPARE(*model.lastCompactionSeq(), quint64(6));
	for(int row = 0; row < contentRowCount(model); ++row)
	{
		QVERIFY(roleOf(model, row, ConversationModel::StaleRole).toBool());
	}
}

void TestConversationModel::splitsMathBlocksAndStreamsRows()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	model.setMessage(assistant(u"a1"_s, {text(
		u"Intro:\n\n"
		"$$E = mc^2$$\n\n"
		"$$\n\\sum_{k=0}^{63} 2^k = 2^{64} - 1\n$$\n\n"
		"\\[\n\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}\n\\]\n\n"
		"```latex\n$$\nx = 1\n$$\n```\n\n"
		"Price is $5 and $10."_s)}));

	QCOMPARE(render(model).size(), 6);
	QCOMPARE(roleOf(model, 0, ConversationModel::KindRole).toString(), u"markdown"_s);
	QCOMPARE(roleOf(model, 0, ConversationModel::ContentRole).toString(), u"Intro:"_s);
	QCOMPARE(roleOf(model, 1, ConversationModel::KindRole).toString(), u"math"_s);
	QCOMPARE(roleOf(model, 1, ConversationModel::ContentRole).toString(), u"E = mc^2"_s);
	QCOMPARE(roleOf(model, 2, ConversationModel::KindRole).toString(), u"math"_s);
	QCOMPARE(roleOf(model, 2, ConversationModel::ContentRole).toString(), u"\\sum_{k=0}^{63} 2^k = 2^{64} - 1"_s);
	QCOMPARE(roleOf(model, 3, ConversationModel::KindRole).toString(), u"math"_s);
	QCOMPARE(roleOf(model, 3, ConversationModel::ContentRole).toString(), u"\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}"_s);
	QCOMPARE(roleOf(model, 4, ConversationModel::KindRole).toString(), u"code"_s);
	QCOMPARE(roleOf(model, 4, ConversationModel::LanguageRole).toString(), u"latex"_s);
	QCOMPARE(roleOf(model, 4, ConversationModel::ContentRole).toString(), u"$$\nx = 1\n$$"_s);
	QCOMPARE(roleOf(model, 5, ConversationModel::KindRole).toString(), u"markdown"_s);
	QCOMPARE(roleOf(model, 5, ConversationModel::ContentRole).toString(), u"Price is $5 and $10."_s);

	// Streaming a multi-line math block followed by prose.
	model.setMessage(assistant(u"a2"_s, {}, false));
	model.appendDelta(u"a2"_s, 0, {Delta::Kind::Text, u"Before\n$$\n"_s});
	const int mathRow = contentRowCount(model) - 1;
	QCOMPARE(roleOf(model, mathRow - 1, ConversationModel::KindRole).toString(), u"markdown"_s);
	QCOMPARE(roleOf(model, mathRow - 1, ConversationModel::ContentRole).toString(), u"Before"_s);
	QCOMPARE(roleOf(model, mathRow, ConversationModel::KindRole).toString(), u"math"_s);
	QVERIFY(roleOf(model, mathRow, ConversationModel::StreamingRole).toBool());

	model.appendDelta(u"a2"_s, 0, {Delta::Kind::Text, u"a = 1\n"_s});
	QCOMPARE(roleOf(model, mathRow, ConversationModel::ContentRole).toString(), u"a = 1"_s);
	QVERIFY(roleOf(model, mathRow, ConversationModel::StreamingRole).toBool());

	model.appendDelta(u"a2"_s, 0, {Delta::Kind::Text, u"$$\nAfter"_s});
	QVERIFY(!roleOf(model, mathRow, ConversationModel::StreamingRole).toBool());
	QCOMPARE(roleOf(model, mathRow + 1, ConversationModel::KindRole).toString(), u"markdown"_s);
	QCOMPARE(roleOf(model, mathRow + 1, ConversationModel::ContentRole).toString(), u"After"_s);
}

void TestConversationModel::stripsSessionEnvelopesAndParsesRichBlocks()
{
	using Kind = refgui::proto::MessageSource::Kind;
	using refgui::session::parseRichBlocks;
	using refgui::session::stripSessionEnvelope;

	const QString peerRaw = u"[Message from session \"helper\" (id ses_p)]\n\nHello **world**!\n\n[Reply with send_message to \"ses_p\" if needed.]"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Peer, peerRaw), u"Hello **world**!"_s);

	const QString peerHeaderWithBodyCrlf = u"[Message from session \"x\" (id y)]\r\n\r\nhi\r\n"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Peer, peerHeaderWithBodyCrlf), u"hi"_s);

	const QString peerMultiLineCrlf = u"[Message from session \"x\" (id y)]\r\n\r\nline1\r\n\r\nline2\r\n\r\n[Reply with send_message to \"y\"]\r\n"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Peer, peerMultiLineCrlf), u"line1\n\nline2"_s);

	const QString spawnRaw = u"[Session created by \"main\" (id ses_m)]\nDo the work\n[When you finish or get blocked, report to \"main\".]"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Spawn, spawnRaw), u"Do the work"_s);

	const QString envelopeOnly = u"[Message from session \"x\" (id y)]\n\n[Reply with send_message to \"y\"]"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Peer, envelopeOnly), envelopeOnly);
	QCOMPARE(stripSessionEnvelope(Kind::Spawn, u"[Session created by \"x\"]\n[When you finish or get blocked]"_s),
	         u"[Session created by \"x\"]\n[When you finish or get blocked]"_s);
	const QString peerOnlyHeader = u"[Message from session \"x\" (id y)]\n\n"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Peer, peerOnlyHeader), peerOnlyHeader);
	const QString spawnOnlyHeader = u"[Session created by \"x\" (id y)]"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Spawn, spawnOnlyHeader), spawnOnlyHeader);
	const QString peerOnlyFooter = u"\n[Reply with send_message to \"y\"]\n"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Peer, peerOnlyFooter), peerOnlyFooter);
	const QString spawnOnlyFooter = u"[When you finish or get blocked, report.]"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Spawn, spawnOnlyFooter), spawnOnlyFooter);
	const QString peerWhitespaceBetween = u"[Message from session \"x\" (id y)]\n   \n\t\r\n[Reply with send_message to \"y\"]"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Peer, peerWhitespaceBetween), peerWhitespaceBetween);
	const QString spawnWhitespaceBetween = u"[Session created by \"x\"]\r\n  \r\n[When you finish or get blocked]"_s;
	QCOMPARE(stripSessionEnvelope(Kind::Spawn, spawnWhitespaceBetween), spawnWhitespaceBetween);
	QCOMPARE(stripSessionEnvelope(Kind::Compaction, peerRaw), peerRaw);

	const QString rich = u"Intro $a+b$\n\n```cpp\nint n = 1;\n```\n\n```mermaid\nflowchart LR\nA-->B\n```\n\n$$E = mc^2$$\n\n| Col | Val |\n| :--- | ---: |\n| x | 1 |"_s;
	const QList<Block> parsed = parseRichBlocks(rich);
	QCOMPARE(parsed.size(), 5);
	QCOMPARE(parsed.at(0).kind, Block::Kind::Markdown);
	QCOMPARE(parsed.at(0).content, u"Intro $a+b$"_s);
	QCOMPARE(parsed.at(1).kind, Block::Kind::Code);
	QCOMPARE(parsed.at(1).language, u"cpp"_s);
	QCOMPARE(parsed.at(1).content, u"int n = 1;"_s);
	QCOMPARE(parsed.at(2).kind, Block::Kind::Code);
	QCOMPARE(parsed.at(2).language, u"mermaid"_s);
	QCOMPARE(parsed.at(3).kind, Block::Kind::Math);
	QCOMPARE(parsed.at(3).content, u"E = mc^2"_s);
	QCOMPARE(parsed.at(4).kind, Block::Kind::Table);
	QCOMPARE(parsed.at(4).tableHeaders, (QStringList{u"Col"_s, u"Val"_s}));
	QCOMPARE(parsed.at(4).tableAlignments, (QStringList{u"left"_s, u"right"_s}));
	QCOMPARE(parsed.at(4).tableRows, (QList<QStringList>{{u"x"_s, u"1"_s}}));
	const QList<Block> inlineTagTable = parseRichBlocks(u"| a | b |\n|---|---|\n| <b>1</b><br>2 | 3 |"_s);
	QCOMPARE(inlineTagTable.size(), 1);
	QCOMPARE(inlineTagTable.at(0).kind, Block::Kind::Table);
	QCOMPARE(inlineTagTable.at(0).tableRows, (QList<QStringList>{{u"<b>1</b><br>2"_s, u"3"_s}}));
	for(const Block& b : parsed)
	{
		QVERIFY(!b.streaming);
		if(b.kind == Block::Kind::Code)
		{
			QVERIFY(b.fenceClosed);
		}
	}
	const QVariantList richSegs = refgui::session::buildRichSegments(rich);
	QCOMPARE(richSegs.size(), 5);
	QVERIFY(!richSegs.at(0).toMap().contains(u"fenceClosed"_s));
	QCOMPARE(richSegs.at(1).toMap().value(u"fenceClosed"_s).toBool(), true);
	QCOMPARE(richSegs.at(2).toMap().value(u"fenceClosed"_s).toBool(), true);
	const QVariantList unclosedSegs = refgui::session::buildRichSegments(u"```svg\n<svg viewBox=\"0 0 10 10\"></svg>"_s);
	QCOMPARE(unclosedSegs.size(), 1);
	QCOMPARE(unclosedSegs.at(0).toMap().value(u"kind"_s).toString(), u"code"_s);
	QCOMPARE(unclosedSegs.at(0).toMap().value(u"fenceClosed"_s).toBool(), false);
}

void TestConversationModel::exposesSenderIdAndRichBlocksAndFoldsSessionMessages()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	using Kind = refgui::proto::MessageSource::Kind;

	const QString peerText = u"[Message from session \"alpha\" (id ses_a)]\n\n"
	                         u"See ![img](https://example.com/a.png) and $x^2$\n\n"
	                         u"```cpp\nint v = 42;\n```\n\n"
	                         u"```mermaid\nflowchart TD\nA-->B\n```\n\n"
	                         u"$$\\frac{1}{2}$$\n\n"
	                         u"| H1 | H2 |\n| :--- | :---: |\n| ![t](https://example.com/b.png) | **ok** |\n\n"
	                         u"[Reply with send_message to \"ses_a\" if needed.]"_s;
	const QString spawnText = u"[Session created by \"orch\" (id ses_o)]\n\nTask *ready*\n\n[When you finish or get blocked, report.]"_s;
	const QString compText = u"Summary line\n\n```sh\necho ok\n```"_s;

	model.setMessage(user(u"u_human"_s, u"plain prompt"_s));
	model.setMessage(user(u"u_peer"_s, peerText, {.kind = Kind::Peer, .fromId = u"ses_a"_s, .fromName = u"alpha"_s, .msgId = u"m1"_s}));
	model.setMessage(user(u"u_spawn"_s, spawnText, {.kind = Kind::Spawn, .fromId = u"ses_o"_s, .fromName = u"orch"_s}));
	model.setMessage(user(u"u_comp"_s, compText, {.kind = Kind::Compaction}));

	// contentRowCount indices: 0 = human, 1 = peer, 2 = spawn, 3 = compaction.
	QCOMPARE(roleOf(model, 0, ConversationModel::SenderIdRole).toString(), QString());
	QCOMPARE(roleOf(model, 1, ConversationModel::SenderIdRole).toString(), u"ses_a"_s);
	QCOMPARE(roleOf(model, 2, ConversationModel::SenderIdRole).toString(), u"ses_o"_s);
	QCOMPARE(roleOf(model, 3, ConversationModel::SenderIdRole).toString(), QString());

	// Peer and spawn start collapsed by default and toggle cleanly.
	QVERIFY(!roleOf(model, 1, ConversationModel::ExpandedRole).toBool());
	QVERIFY(!roleOf(model, 2, ConversationModel::ExpandedRole).toBool());
	const int peerModelRow = rowOfKind(model, kindName(Block::Kind::User), 1);
	const int spawnModelRow = rowOfKind(model, kindName(Block::Kind::User), 2);
	QVERIFY(peerModelRow >= 0 && spawnModelRow >= 0);

	QSignalSpy changedSpy(&model, &QAbstractItemModel::dataChanged);
	model.toggleExpanded(peerModelRow);
	QVERIFY(model.index(peerModelRow).data(ConversationModel::ExpandedRole).toBool());
	QVERIFY(!model.index(spawnModelRow).data(ConversationModel::ExpandedRole).toBool());
	QCOMPARE(changedSpy.count(), 1);
	QVERIFY(changedSpy.first().at(2).value<QList<int>>().contains(ConversationModel::ExpandedRole));

	// Default expansion reset emits ExpandedRole for Peer/Spawn/Compaction and clears overrides.
	model.setDefaultExpansion(false, false);
	QVERIFY(!model.index(peerModelRow).data(ConversationModel::ExpandedRole).toBool());
	model.toggleExpanded(spawnModelRow);
	QVERIFY(model.index(spawnModelRow).data(ConversationModel::ExpandedRole).toBool());
	model.toggleExpanded(spawnModelRow);
	QVERIFY(!model.index(spawnModelRow).data(ConversationModel::ExpandedRole).toBool());

	// Non-foldable blocks return empty richBlocks.
	QVERIFY(roleOf(model, 0, ConversationModel::RichBlocksRole).toList().isEmpty());
	const int firstMeta = rowOfKind(model, kindName(Block::Kind::Meta), 0);
	QVERIFY(model.index(firstMeta).data(ConversationModel::RichBlocksRole).toList().isEmpty());

	// Peer richBlocks: envelope stripped, markdown/table/code/math raw.
	const QVariantList peerSegments = model.index(peerModelRow).data(ConversationModel::RichBlocksRole).toList();
	QCOMPARE(peerSegments.size(), 5);
	const QVariantMap mdSeg = peerSegments.at(0).toMap();
	QCOMPARE(mdSeg.value(u"kind"_s).toString(), u"markdown"_s);
	QVERIFY(!mdSeg.value(u"content"_s).toString().contains(u"[Message from session"_s));
	QVERIFY(!mdSeg.value(u"content"_s).toString().contains(u"[Reply with send_message"_s));
	QVERIFY(mdSeg.value(u"content"_s).toString().contains(u"![img](https://example.com/a.png)"_s));
	QVERIFY(mdSeg.value(u"content"_s).toString().contains(u"$x^2$"_s));
	const QStringList expectedSegKeys{u"content"_s, u"kind"_s, u"language"_s, u"tableAlignments"_s, u"tableHeaders"_s, u"tableRows"_s};
	QCOMPARE(mdSeg.keys(), expectedSegKeys);
	const QVariantMap cppSeg = peerSegments.at(1).toMap();
	QCOMPARE(cppSeg.value(u"kind"_s).toString(), u"code"_s);
	QCOMPARE(cppSeg.value(u"language"_s).toString(), u"cpp"_s);
	QCOMPARE(cppSeg.value(u"content"_s).toString(), u"int v = 42;"_s);

	const QVariantMap mermaidSeg = peerSegments.at(2).toMap();
	QCOMPARE(mermaidSeg.value(u"kind"_s).toString(), u"code"_s);
	QCOMPARE(mermaidSeg.value(u"language"_s).toString(), u"mermaid"_s);
	QCOMPARE(mermaidSeg.value(u"content"_s).toString(), u"flowchart TD\nA-->B"_s);

	const QVariantMap mathSeg = peerSegments.at(3).toMap();
	QCOMPARE(mathSeg.value(u"kind"_s).toString(), u"math"_s);
	QCOMPARE(mathSeg.value(u"content"_s).toString(), u"\\frac{1}{2}"_s);

	const QVariantMap tableSeg = peerSegments.at(4).toMap();
	QCOMPARE(tableSeg.value(u"kind"_s).toString(), u"table"_s);
	QCOMPARE(tableSeg.value(u"tableHeaders"_s).toStringList(), (QStringList{u"H1"_s, u"H2"_s}));
	QCOMPARE(tableSeg.value(u"tableAlignments"_s).toStringList(), (QStringList{u"left"_s, u"center"_s}));
	QCOMPARE(tableSeg.value(u"tableRows"_s).toList().at(0).toStringList(), (QStringList{u"![t](https://example.com/b.png)"_s, u"**ok**"_s}));
	QCOMPARE(tableSeg.keys(), expectedSegKeys);

	// Spawn and Compaction richBlocks.
	const QVariantList spawnSegments = model.index(spawnModelRow).data(ConversationModel::RichBlocksRole).toList();
	QCOMPARE(spawnSegments.size(), 1);
	QCOMPARE(spawnSegments.at(0).toMap().value(u"content"_s).toString(), u"Task *ready*"_s);

	const QVariantList compSegments = roleOf(model, 3, ConversationModel::RichBlocksRole).toList();
	QCOMPARE(compSegments.size(), 2);
	QCOMPARE(compSegments.at(0).toMap().value(u"kind"_s).toString(), u"markdown"_s);
	QCOMPARE(compSegments.at(1).toMap().value(u"kind"_s).toString(), u"code"_s);
	QCOMPARE(compSegments.at(1).toMap().value(u"language"_s).toString(), u"sh"_s);
}

void TestConversationModel::compactionDisplayPreservesRawText()
{
	using Kind = refgui::proto::MessageSource::Kind;
	using refgui::session::buildRichSegments;
	ConversationModel model;
	const QString id = u"summary"_s;
	const QString header = u"[Context compacted. Summary of the conversation so far:]"_s;
	const QString todo = u"[Todo list at compaction time (may be stale or inaccurate; prefer the summary above):]"_s;
	const QString footer = u"[Continue from here.]"_s;
	const QString gap = u"\n\n"_s;
	const auto wrap = [&](const QString& body) -> QString { return header + gap + body + gap + footer; };
	const QString summary = u"## 进度\n正文中提到 [Continue from here.]，这句要保留。"_s;
	const QString items = u"- [ ] 等待\n- [~] 处理 **中文**\n- [x] 已完成\n- [-] 取消，说明含 [Continue from here.]"_s;
	const QString snapshot = gap + todo + gap + items;
	const QString raw = wrap(summary + snapshot);
	const QString display = summary + gap + items;

	// Use the same id throughout to exercise invalidation after reading the cache.
	const auto check = [&](const QString& input, const QString& expected) {
		model.setMessage(user(id, input, {.kind = Kind::Compaction}));
		const QVariantList segments = roleOf(model, 0, ConversationModel::RichBlocksRole).toList();
		QCOMPARE(segments, buildRichSegments(expected));
		QCOMPARE(roleOf(model, 0, ConversationModel::RichBlocksRole).toList(), segments);
		QCOMPARE(roleOf(model, 0, ConversationModel::ContentRole).toString(), input);
		QCOMPARE(model.messageText(id), input);
	};
	check(raw, display);
	QCOMPARE(roleOf(model, 0, ConversationModel::RichBlocksRole).toList().value(0).toMap().value(u"content"_s).toString(), display);
	{
		QSignalSpy changed(&model, &QAbstractItemModel::dataChanged);
		check(wrap(summary), summary);
		QVERIFY(!changed.isEmpty());
		QVERIFY(changed.first().at(2).value<QList<int>>().contains(ConversationModel::RichBlocksRole));
	}
	const auto crlf = [](QString text) { return text.replace(u"\n"_s, u"\r\n"_s); };
	check(crlf(raw), crlf(display));
	check(crlf(wrap(summary)), crlf(summary));
	check(wrap(summary + crlf(gap) + todo + gap + items), summary + crlf(gap) + items);
	check(wrap(raw), raw); // never peel a nested summary
	check(wrap(summary + snapshot + snapshot), summary + snapshot + gap + items);
	const QString repeated = u"- [~]   [link](https://example.com) "_s + todo + u"\n- [~]   [link](https://example.com) "_s + todo;
	check(wrap(items + gap + todo + gap + repeated), items + gap + repeated);

	// No reliable envelope or no summary before the snapshot: preserve everything.
	const QStringList unchanged{summary, raw.sliced(1), raw.chopped(1), u"prefix "_s + raw, raw + u'\n', raw + u" extra"_s,
	                            header.toLower() + gap + summary + gap + footer, header + gap + summary + gap + footer.toUpper(),
	                            header + u'\n' + summary + gap + footer, header + gap + summary + u'\n' + footer,
	                            header + gap + summary + u"\r\n\n"_s + footer, wrap(snapshot),
	                            header + gap + footer, wrap(QString()), wrap(u" \t "_s), wrap(todo + gap + items), wrap(u" \t"_s + snapshot)};
	for(const QString& input : unchanged)
	{
		check(input, input);
	}

	// A questionable snapshot is still part of the body, including its heading.
	const QStringList suspect{QString(), u"- [ ]"_s, u"- [~] \t "_s, u"- [X] done"_s, u"- [?] unknown"_s, u" - [x] indented"_s,
	                          u"- [x]\tmissing space"_s, items + u"\n- continuation"_s, items + u"\n\n- [ ] gap"_s,
	                          items + u"\nextra"_s, items + u'\n', items + u"\r- continuation"_s};
	for(const QString& list : suspect)
	{
		const QString body = summary + gap + todo + gap + list;
		check(wrap(body), body);
	}
	const QStringList ambiguous{summary + u"\n> "_s + todo + gap + items, summary + u'\n' + todo + gap + items,
	                            summary + gap + todo + u'\n' + items, summary + gap + todo.toUpper() + gap + items,
	                            summary + snapshot + gap + todo + gap + u"- note"_s,
	                            summary + u"\n\n~~~md"_s + snapshot, summary + u"\n\n````md\n```"_s + snapshot};
	for(const QString& body : ambiguous)
	{
		check(wrap(body), body);
	}

	const QString rich = u"```text\n"_s + raw + u"\n```\n\n$$x^2$$\n\n| A | B |\n| --- | --- |\n| 1 | 2 |"_s;
	check(wrap(rich + snapshot), rich + gap + items);
	const QVariantList segments = roleOf(model, 0, ConversationModel::RichBlocksRole).toList();
	QCOMPARE(segments.size(), 4);
	QCOMPARE(segments.at(0).toMap().value(u"kind"_s).toString(), u"code"_s);
	QCOMPARE(segments.at(0).toMap().value(u"content"_s).toString(), raw);
	QCOMPARE(segments.at(1).toMap().value(u"kind"_s).toString(), u"math"_s);
	QCOMPARE(segments.at(2).toMap().value(u"kind"_s).toString(), u"table"_s);
	QCOMPARE(segments.at(3).toMap().value(u"content"_s).toString(), items);

	// A reset and an older page must derive each display from its own message.
	model.reset({user(id, raw, {.kind = Kind::Compaction})}, 2, 1);
	QCOMPARE(roleOf(model, 0, ConversationModel::RichBlocksRole).toList(), buildRichSegments(display));
	model.prependPage({user(u"old"_s, wrap(summary), {.kind = Kind::Compaction})}, 0);
	QVERIFY(roleOf(model, 0, ConversationModel::StaleRole).toBool());
	QCOMPARE(roleOf(model, 0, ConversationModel::RichBlocksRole).toList(), buildRichSegments(summary));
	QCOMPARE(model.messageText(u"old"_s), wrap(summary));
	QCOMPARE(roleOf(model, 1, ConversationModel::RichBlocksRole).toList(), buildRichSegments(display));
	QCOMPARE(model.messageText(id), raw);

	// Same text (and id), different source: never reuse the stripped segments.
	model.reset({user(id, raw, {.kind = Kind::Compaction})});
	QCOMPARE(roleOf(model, 0, ConversationModel::RichBlocksRole).toList(), buildRichSegments(display));
	for(Kind kind : {Kind::Peer, Kind::Spawn})
	{
		model.setMessage(user(id, raw, {.kind = kind}));
		QCOMPARE(roleOf(model, 0, ConversationModel::RichBlocksRole).toList(), buildRichSegments(raw));
		check(raw, display);
	}
	model.setMessage(user(id, raw));
	auto send = tool(u"send_message"_s, u"send"_s, ToolState::Done);
	std::get<refgui::proto::ToolPart>(send).input = QJsonObject{{u"message"_s, raw}};
	model.setMessage(assistant(u"assistant"_s, {text(raw), send}));
	for(int row : {0, 1})
	{
		QCOMPARE(roleOf(model, row, ConversationModel::ContentRole).toString(), raw);
		QVERIFY(roleOf(model, row, ConversationModel::RichBlocksRole).toList().isEmpty());
	}
	QCOMPARE(roleOf(model, 2, ConversationModel::RichBlocksRole).toList(), buildRichSegments(raw));
}

void TestConversationModel::exposesPeerMessageIdAndSessionToolRichBlocks()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	using Kind = refgui::proto::MessageSource::Kind;
	using refgui::proto::ToolPart;

	const auto sessionTool = [](const QString& callId, const QString& name, const QJsonObject& input, const QString& output = {}, const QJsonObject& meta = {}) {
		return ToolPart{.callId = callId,
		                .name = name,
		                .purpose = u"cross-session"_s,
		                .input = input,
		                .state = ToolState::Done,
		                .output = output.isEmpty() ? std::nullopt : std::optional<QString>(output),
		                .meta = meta,
		                .time = StartTime};
	};

	const QString richPayload = u"Hello **peer** and $a^2$\n\n```cpp\nint x = 1;\n```\n\n```mermaid\nflowchart LR\nA-->B\n```\n\n$$E = mc^2$$\n\n| K | V |\n| :--- | ---: |\n| A | 1 |"_s;
	model.setMessage(user(u"u_peer"_s, u"hi"_s, {.kind = Kind::Peer, .fromId = u"ses_a"_s, .fromName = u"alpha"_s, .msgId = u"msg_src_1"_s}));
	model.setMessage(user(u"u_spawn"_s, u"go"_s, {.kind = Kind::Spawn, .fromId = u"ses_a"_s, .fromName = u"alpha"_s}));
	model.setMessage(assistant(u"a1"_s, {
		sessionTool(u"c1"_s, u"send_message"_s, QJsonObject{{u"to"_s, u"alpha"_s}, {u"message"_s, richPayload}}),
		sessionTool(u"c2"_s, u"create_session"_s, QJsonObject{{u"name"_s, u"worker"_s}, {u"prompt"_s, u"Task *one*"_s}}),
		sessionTool(u"c3"_s, u"resume_session"_s, QJsonObject{{u"session"_s, u"worker"_s}, {u"prompt"_s, u"Resume **now**"_s}}),
		tool(u"bash"_s, u"ls"_s, ToolState::Done, u"ok"_s),
	}));

	const int peerRow = rowOfKind(model, kindName(Block::Kind::User), 0);
	const int spawnRow = rowOfKind(model, kindName(Block::Kind::User), 1);
	const int sendRow = rowOfKind(model, kindName(Block::Kind::Tool), 0);
	const int createRow = rowOfKind(model, kindName(Block::Kind::Tool), 1);
	const int resumeRow = rowOfKind(model, kindName(Block::Kind::Tool), 2);
	const int bashRow = rowOfKind(model, kindName(Block::Kind::Tool), 3);
	QCOMPARE(peerRow, 0);
	QCOMPARE(spawnRow, 1);
	QCOMPARE(sendRow, 2);
	QCOMPARE(createRow, 3);
	QCOMPARE(resumeRow, 4);
	QCOMPARE(bashRow, 5);
	QCOMPARE(model.index(6).data(ConversationModel::KindRole).toString(), kindName(Block::Kind::Meta));
	QVERIFY(!model.index(peerRow).data(ConversationModel::TightAfterRole).toBool());
	QVERIFY(!model.index(spawnRow).data(ConversationModel::TightAfterRole).toBool());
	QVERIFY(!model.index(sendRow).data(ConversationModel::TightAfterRole).toBool());
	QVERIFY(model.index(bashRow).data(ConversationModel::TightAfterRole).toBool());
	QVERIFY(!model.index(peerRow).data(ConversationModel::FollowedByReasoningRole).toBool());
	QVERIFY(!model.index(spawnRow).data(ConversationModel::FollowedByReasoningRole).toBool());

	QCOMPARE(model.index(peerRow).data(ConversationModel::PeerMessageIdRole).toString(), u"msg_src_1"_s);
	QCOMPARE(model.index(spawnRow).data(ConversationModel::PeerMessageIdRole).toString(), QString());
	QCOMPARE(model.index(sendRow).data(ConversationModel::PeerMessageIdRole).toString(), QString());

	const QVariantList sendSegs = model.index(sendRow).data(ConversationModel::RichBlocksRole).toList();
	QCOMPARE(sendSegs.size(), 5);
	QCOMPARE(sendSegs.at(0).toMap().value(u"kind"_s).toString(), u"markdown"_s);
	QCOMPARE(sendSegs.at(1).toMap().value(u"kind"_s).toString(), u"code"_s);
	QCOMPARE(sendSegs.at(1).toMap().value(u"language"_s).toString(), u"cpp"_s);
	QCOMPARE(sendSegs.at(2).toMap().value(u"kind"_s).toString(), u"code"_s);
	QCOMPARE(sendSegs.at(2).toMap().value(u"language"_s).toString(), u"mermaid"_s);
	QCOMPARE(sendSegs.at(3).toMap().value(u"kind"_s).toString(), u"math"_s);
	QCOMPARE(sendSegs.at(4).toMap().value(u"kind"_s).toString(), u"table"_s);

	const QVariantList createSegs = model.index(createRow).data(ConversationModel::RichBlocksRole).toList();
	QCOMPARE(createSegs.size(), 1);
	QCOMPARE(createSegs.at(0).toMap().value(u"content"_s).toString(), u"Task *one*"_s);

	const QVariantList resumeSegs = model.index(resumeRow).data(ConversationModel::RichBlocksRole).toList();
	QCOMPARE(resumeSegs.size(), 1);
	QCOMPARE(resumeSegs.at(0).toMap().value(u"content"_s).toString(), u"Resume **now**"_s);

	QVERIFY(model.index(bashRow).data(ConversationModel::RichBlocksRole).toList().isEmpty());

	// Updating a streaming send_message input notifies RichBlocksRole and updates segments.
	model.setMessage(assistant(u"a2"_s, {sessionTool(u"c4"_s, u"send_message"_s, QJsonObject{})}, false));
	const int streamToolRow = rowOfKind(model, kindName(Block::Kind::Tool), 4);
	QVERIFY(streamToolRow >= 0);
	QVERIFY(model.index(streamToolRow).data(ConversationModel::RichBlocksRole).toList().isEmpty());
	QSignalSpy changedSpy(&model, &QAbstractItemModel::dataChanged);
	QVERIFY(model.setPart(u"a2"_s, 0, sessionTool(u"c4"_s, u"send_message"_s, QJsonObject{{u"to"_s, u"beta"_s}, {u"message"_s, u"Updated **body**"_s}})));
	bool sawRichChange = false;
	for(const QList<QVariant>& call : changedSpy)
	{
		const QList<int> roles = call.at(2).value<QList<int>>();
		if(roles.isEmpty() || roles.contains(ConversationModel::RichBlocksRole))
		{
			sawRichChange = true;
			break;
		}
	}
	QVERIFY(sawRichChange);
	const QVariantList updatedSegs = model.index(streamToolRow).data(ConversationModel::RichBlocksRole).toList();
	QCOMPARE(updatedSegs.size(), 1);
	QCOMPARE(updatedSegs.at(0).toMap().value(u"content"_s).toString(), u"Updated **body**"_s);

	// FollowedByReasoningRole tracks whether the immediately following row is a Reasoning block.
	model.setMessage(user(u"u_peer_r"_s, u"check"_s, {.kind = Kind::Peer, .fromId = u"ses_a"_s, .fromName = u"alpha"_s}));
	const int peerBeforeReasoningRow = model.rowCount() - 1;
	QVERIFY(!model.index(peerBeforeReasoningRow).data(ConversationModel::FollowedByReasoningRole).toBool());
	QSignalSpy reasoningFollowSpy(&model, &QAbstractItemModel::dataChanged);
	model.setMessage(assistant(u"a3"_s, {reasoning(u"Thinking..."_s), text(u"Done."_s)}));
	QVERIFY(model.index(peerBeforeReasoningRow).data(ConversationModel::FollowedByReasoningRole).toBool());
	bool sawFollowedByReasoningChange = false;
	for(const QList<QVariant>& call : reasoningFollowSpy)
	{
		const QList<int> roles = call.at(2).value<QList<int>>();
		if(call.at(0).toModelIndex().row() <= peerBeforeReasoningRow
		   && call.at(1).toModelIndex().row() >= peerBeforeReasoningRow
		   && (roles.isEmpty() || roles.contains(ConversationModel::FollowedByReasoningRole)))
		{
			sawFollowedByReasoningChange = true;
			break;
		}
	}
	QVERIFY(sawFollowedByReasoningChange);
	model.removeMessage(u"a3"_s);
	QVERIFY(!model.index(peerBeforeReasoningRow).data(ConversationModel::FollowedByReasoningRole).toBool());
}

void TestConversationModel::looksUpSeqOfMessageAndToolMatches()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);
	using refgui::proto::ToolPart;

	const auto sessionTool = [](const QString& callId, const QString& name, const QJsonObject& input, const QString& output, const QJsonObject& meta) {
		return ToolPart{.callId = callId,
		                .name = name,
		                .input = input,
		                .state = ToolState::Done,
		                .output = output.isEmpty() ? std::nullopt : std::optional<QString>(output),
		                .meta = meta,
		                .time = StartTime};
	};

	model.reset({
		user(u"u0"_s, u"hi"_s),
		assistant(u"a0"_s, {
			sessionTool(u"c1"_s, u"send_message"_s, QJsonObject{{u"to"_s, u"b"_s}, {u"message"_s, u"m1"_s}}, u"Delivered"_s, QJsonObject{{u"session_id"_s, u"ses_b"_s}, {u"message_id"_s, u"m_peer_1"_s}}),
			sessionTool(u"c2"_s, u"create_session"_s, QJsonObject{{u"name"_s, u"w"_s}, {u"prompt"_s, u"p"_s}}, u"Created"_s, QJsonObject{{u"session_id"_s, u"ses_child_1"_s}}),
			sessionTool(u"c3"_s, u"send_message"_s, QJsonObject{{u"to"_s, u"b"_s}, {u"message"_s, u"dup"_s}}, u"Delivered"_s, QJsonObject{{u"message_id"_s, u"m_dup"_s}}),
		}),
		user(u"u1"_s, u"next"_s),
		assistant(u"a1"_s, {
			sessionTool(u"c4"_s, u"resume_session"_s, QJsonObject{{u"session"_s, u"w"_s}, {u"prompt"_s, u"go"_s}}, u"Resumed session \"w\" (id ses_child_2). Delivered prompt (message id m_peer_2)."_s, QJsonObject{}),
			sessionTool(u"c5"_s, u"send_message"_s, QJsonObject{{u"to"_s, u"b"_s}, {u"message"_s, u"dup2"_s}}, u"Delivered"_s, QJsonObject{{u"message_id"_s, u"m_dup"_s}}),
		}),
	}, 10, 5);

	QCOMPARE(model.seqOfMessage(u"u0"_s), std::optional<quint64>(5));
	QCOMPARE(model.seqOfMessage(u"a0"_s), std::optional<quint64>(6));
	QCOMPARE(model.seqOfMessage(u"a1"_s), std::optional<quint64>(8));
	QVERIFY(!model.seqOfMessage(u"missing"_s));
	QVERIFY(!model.seqOfMessage(QString()));

	QCOMPARE(model.findToolMatchSeq(u"peer_msg"_s, u"m_peer_1"_s), std::optional<quint64>(6));
	QCOMPARE(model.findToolMatchSeq(u"peer_msg"_s, u"m_peer_2"_s), std::optional<quint64>(8));
	QCOMPARE(model.findToolMatchSeq(u"spawn_child"_s, u"ses_child_1"_s), std::optional<quint64>(6));
	QCOMPARE(model.findToolMatchSeq(u"peer_msg"_s, u"m_dup"_s), std::optional<quint64>(8)); // reverse scan finds newest
	QVERIFY(!model.findToolMatchSeq(u"peer_msg"_s, u"nope"_s));
	QVERIFY(!model.findToolMatchSeq(QString(), u"m_peer_1"_s));
}

void TestConversationModel::svgFenceClosureSurvivesFinishAndRewrites()
{
	ConversationModel model;
	QAbstractItemModelTester tester(&model, QAbstractItemModelTester::FailureReportingMode::QtTest);

	// 1. Streaming SVG fence: remains fenceClosed=false while open, flips true once closed even while later prose streams.
	model.setMessage(assistant(u"a1"_s, {}, false));
	model.appendDelta(u"a1"_s, 0, {Delta::Kind::Text, u"```SVG title\r\n<svg viewBox=\"0 0 20 10\">"_s});
	QCOMPARE(roleOf(model, 0, ConversationModel::KindRole).toString(), u"code"_s);
	QCOMPARE(roleOf(model, 0, ConversationModel::LanguageRole).toString(), u"SVG"_s);
	QCOMPARE(roleOf(model, 0, ConversationModel::StreamingRole).toBool(), true);
	QCOMPARE(roleOf(model, 0, ConversationModel::FenceClosedRole).toBool(), false);

	model.appendDelta(u"a1"_s, 0, {Delta::Kind::Text, u"<rect width=\"20\" height=\"10\"/></svg>\r\n``"_s});
	QCOMPARE(roleOf(model, 0, ConversationModel::FenceClosedRole).toBool(), false);

	QSignalSpy dataChangedSpy(&model, &QAbstractItemModel::dataChanged);
	model.appendDelta(u"a1"_s, 0, {Delta::Kind::Text, u"`\r\nStill streaming..."_s});
	QCOMPARE(roleOf(model, 0, ConversationModel::StreamingRole).toBool(), false);
	QCOMPARE(roleOf(model, 0, ConversationModel::FenceClosedRole).toBool(), true);
	QCOMPARE(roleOf(model, 1, ConversationModel::KindRole).toString(), u"markdown"_s);
	QCOMPARE(roleOf(model, 1, ConversationModel::StreamingRole).toBool(), true);
	bool sawFenceClosedRole = false;
	for(const QVariantList& call : std::as_const(dataChangedSpy))
	{
		const QList<int> roles = call.at(2).value<QList<int>>();
		if(roles.contains(ConversationModel::FenceClosedRole))
		{
			sawFenceClosedRole = true;
			break;
		}
	}
	QVERIFY(sawFenceClosedRole);

	// 2. Unclosed SVG fence stays fenceClosed=false even after message finishes with complete </svg>.
	const QString unclosedSvg = u"~~~svg\n<svg viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\"/></svg>"_s;
	model.setMessage(assistant(u"a2"_s, {text(unclosedSvg)}, true));
	const int unclosedRow = contentRowCount(model) - 1;
	QCOMPARE(roleOf(model, unclosedRow, ConversationModel::KindRole).toString(), u"code"_s);
	QCOMPARE(roleOf(model, unclosedRow, ConversationModel::LanguageRole).toString(), u"svg"_s);
	QCOMPARE(roleOf(model, unclosedRow, ConversationModel::StreamingRole).toBool(), false);
	QCOMPARE(roleOf(model, unclosedRow, ConversationModel::FenceClosedRole).toBool(), false);

	// 3. Rewriting history to close the fence (same code body) notifies FenceClosedRole.
	dataChangedSpy.clear();
	model.setMessage(assistant(u"a2"_s, {text(unclosedSvg + u"\n~~~"_s)}, true));
	QCOMPARE(roleOf(model, unclosedRow, ConversationModel::FenceClosedRole).toBool(), true);
	bool notifiedOnRewrite = false;
	for(const QVariantList& call : std::as_const(dataChangedSpy))
	{
		const QList<int> roles = call.at(2).value<QList<int>>();
		if(roles.contains(ConversationModel::FenceClosedRole))
		{
			notifiedOnRewrite = true;
			break;
		}
	}
	QVERIFY(notifiedOnRewrite);

	// 4. Four-backtick fence containing triple backticks and closing fence without trailing LF.
	const QString longFence = u"````SvG\n<svg viewBox=\"0 0 10 10\"><text>```</text></svg>\n````"_s;
	model.setMessage(assistant(u"a3"_s, {text(longFence)}, true));
	const int longRow = contentRowCount(model) - 1;
	QCOMPARE(roleOf(model, longRow, ConversationModel::KindRole).toString(), u"code"_s);
	QCOMPARE(roleOf(model, longRow, ConversationModel::LanguageRole).toString(), u"SvG"_s);
	QCOMPARE(roleOf(model, longRow, ConversationModel::FenceClosedRole).toBool(), true);
	QCOMPARE(roleOf(model, longRow, ConversationModel::ContentRole).toString(), u"<svg viewBox=\"0 0 10 10\"><text>```</text></svg>"_s);
}
int main(int argc, char** argv)
{
	qputenv("QT_QPA_PLATFORM", "offscreen");
	QGuiApplication app(argc, argv);
	TestConversationModel test;
	return QTest::qExec(&test, argc, argv);
}
#include "tst_conversation_model.moc"
