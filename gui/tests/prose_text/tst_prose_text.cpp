#include "app/clipboard.h"
#include "app/markdown_document.h"
#include <QQuickAsyncImageProvider>
#include <QQuickTextureFactory>
#include "app/link_colorizer.h"
#include "app/system_fonts.h"
#include "math/math_image_provider.h"
#include "session/markdown_text.h"

#include <QColor>
#include <QClipboard>
#include <QFont>
#include <QGuiApplication>
#include <QImage>
#include <QQmlComponent>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQuickItem>
#include <QQuickStyle>
#include <QQuickTextDocument>
#include <QQuickWindow>
#include <QRectF>
#include <QSignalSpy>
#include <QTextBlock>
#include <QTextCharFormat>
#include <QTextCursor>
#include <QTextDocument>
#include <QTextFormat>
#include <QTextFragment>
#include <QTextImageFormat>
#include <QTextLayout>
#include <QUrl>
#include <QtGlobal>
#include <QtTest>

#include <algorithm>
#include <cmath>
#include <memory>
#include <optional>

using namespace Qt::StringLiterals;
using refgui::session::CjkEmphasisSentinel;

namespace
{

constexpr int WindowWidth = 640;
constexpr int WindowHeight = 480;
constexpr int MathWaitTimeoutMs = 5000;

std::optional<QTextImageFormat> findFirstImageFormat(const QTextDocument* doc)
{
	if(!doc)
	{
		return std::nullopt;
	}
	for(QTextBlock block = doc->begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			const QTextCharFormat fmt = it.fragment().charFormat();
			if(fmt.isImageFormat())
			{
				return fmt.toImageFormat();
			}
		}
	}
	return std::nullopt;
}

bool hasWeightOver(const QTextDocument* doc, const QString& needle, bool expectedBold, qsizetype from = 0)
{
	if(!doc || needle.isEmpty())
	{
		return false;
	}
	const QString plain = doc->toPlainText();
	const qsizetype start = plain.indexOf(needle, from);
	if(start < 0)
	{
		return false;
	}
	const qsizetype end = start + needle.size();
	qsizetype checked = 0;
	for(QTextBlock block = doc->begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			const QTextFragment fragment = it.fragment();
			const qsizetype fragStart = fragment.position();
			const qsizetype fragEnd = fragStart + fragment.length();
			const qsizetype overlapStart = std::max(start, fragStart);
			const qsizetype overlapEnd = std::min(end, fragEnd);
			if(overlapStart < overlapEnd)
			{
				const bool isBold = fragment.charFormat().fontWeight() >= QFont::Bold;
				if(isBold != expectedBold)
				{
					return false;
				}
				checked += overlapEnd - overlapStart;
			}
		}
	}
	return checked == needle.size();
}

class PreviewResponse : public QQuickImageResponse
{
public:
	QString error;
	bool cancelled = false;
	void cancel() override { cancelled = true; }
	QString errorString() const override { return error; }
	QQuickTextureFactory* textureFactory() const override
	{
		QImage image(200, 100, QImage::Format_ARGB32);
		image.fill(Qt::red);
		return QQuickTextureFactory::textureFactoryForImage(image);
	}
	void complete() { emit finished(); }
};

class PreviewProvider : public QQuickAsyncImageProvider
{
public:
	QStringList keys;
	QList<PreviewResponse*> requests;
	QQuickImageResponse* requestImageResponse(const QString& id, const QSize&) override
	{
		keys.append(id);
		requests.append(new PreviewResponse);
		return requests.last();
	}
};

struct ProseFixture
{
	std::unique_ptr<QQmlEngine> engine;
	std::unique_ptr<QSignalSpy> warningSpy;
	QQuickWindow window;
	std::unique_ptr<QObject> root;
	QQuickItem* prose = nullptr;
	QTextDocument* doc = nullptr;

	bool create(const QByteArray& qmlSource, refgui::math::MathService* mathService = nullptr)
	{
		engine = std::make_unique<QQmlEngine>();
		warningSpy = std::make_unique<QSignalSpy>(engine.get(), &QQmlEngine::warnings);
		if(mathService)
		{
			engine->rootContext()->setContextProperty(u"MathRenderer"_s, mathService);
		}

		QQmlComponent component(engine.get());
		component.setData(qmlSource, QUrl());
		if(!component.isReady())
		{
			qWarning().noquote() << component.errorString();
			return false;
		}
		root.reset(component.create());
		if(!root)
		{
			qWarning().noquote() << component.errorString();
			return false;
		}
		prose = qobject_cast<QQuickItem*>(root.get());
		if(!prose)
		{
			return false;
		}

		window.resize(WindowWidth, WindowHeight);
		prose->setParentItem(window.contentItem());
		window.show();
		if(!QTest::qWaitForWindowExposed(&window))
		{
			return false;
		}
		window.requestActivate();
		if(!QTest::qWaitFor([this] { return window.isActive(); }))
		{
			return false;
		}
		prose->forceActiveFocus();
		if(!QTest::qWaitFor([this] { return prose->hasActiveFocus(); }))
		{
			return false;
		}

		auto* docWrapper = prose->property("textDocument").value<QQuickTextDocument*>();
		doc = docWrapper ? docWrapper->textDocument() : nullptr;
		return doc != nullptr;
	}

	void flush() const
	{
		QGuiApplication::processEvents();
	}

	QList<QQuickItem*> delegates(const QString& name) const
	{
		QList<QQuickItem*> items;
		const auto children = prose->childItems();
		for(auto* item : children)
		{
			if(item->objectName() == name)
			{
				items.append(item);
			}
		}
		return items;
	}

	void selectSubstring(const QString& needle) const
	{
		const QString plain = doc->toPlainText();
		const qsizetype idx = plain.indexOf(needle);
		QVERIFY2(idx >= 0, qPrintable(u"Substring not found: %1 in %2"_s.arg(needle, plain)));
		const int start = static_cast<int>(idx);
		const int end = start + static_cast<int>(needle.size());
		QVERIFY(QMetaObject::invokeMethod(prose, "select", Q_ARG(int, start), Q_ARG(int, end)));
	}
};

const QByteArray MarkdownProseQml = QByteArrayLiteral(R"qml(
import QtQuick
import RefGui

ProseText {
	width: 600
	textFormat: TextEdit.MarkdownText
	function setUiScale(factor) {
		UiScale.factor = factor
	}
	function setDarkTheme(dark) {
		Theme.dark = dark
	}
}
)qml");

const QByteArray PlainProseQml = QByteArrayLiteral(R"qml(
import QtQuick
import RefGui

ProseText {
	width: 600
	textFormat: TextEdit.PlainText
}
)qml");

} // namespace

class TestProseText : public QObject
{
	Q_OBJECT

private slots:
	void initTestCase();
	void orderedListItemCopyHasNoLeadingNewline();
	void unorderedListItemCopyHasNoLeadingNewline();
	void extendedTaskDecorations();
	void taskDecorationFollowsFirstLineBaseline();
	void embeddedCodeScrollsIndependently();
	void embeddedLayoutFollowsReplacements();
	void bmpAndNonBmpEmojiSelectionAndCopy();
	void multiParagraphCopyNormalizesParagraphSeparator();
	void plainTextCopyUnchanged();
	void inlineMathRasterizesAtLeast2xAndAlignsFormatToDevicePixels();
	void cjkFriendlyEmphasisRendersAndCopiesCleanly();
	void cjkFriendlyEmphasisCleansWhileStreamingAndRespectsPlainAndSentinel();
	void cjkFriendlyBoldAndInlineMathCooperate();
	void headingCodeSpanInProseText();
	void streamingCommittedInlineMathRenders();
	void committedMathAtBlockEndSurvivesTailInsert();
	void headingMathKeepsSizeAfterRekey();
	void selectionSurvivesTailAppend();
	void caretFollowsEnd();
	void noUndoGrowth();
	void mathImageDoesNotCorruptTail();
	void themeChangeReimports();
	void trailingCharsAfterStreamingEndsStayInSameBlock();
	void tailInlineMathRendersAfterStreamingEndsAndAppendsCleanly();
	void linkReferenceDefinitionResolvesAcrossBlocksWhenStreamingEnds();
	void inlinePreviewUsesOnlyChatProvider();
	void cachesWebImageSources();
	void coalescesRuntimeUpdatesAndSkipsNoopReimports();
	void embeddedCodeKeepsStableIdAcrossThemeChangeAndAvoidsRedundantLayout();
};

void TestProseText::initTestCase()
{
	QQuickStyle::setStyle(u"Basic"_s);
}

void TestProseText::orderedListItemCopyHasNoLeadingNewline()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("markdownSource", u"1. alpha\n2. ✅ 三端智能体颜色统一"_s);
	f.flush();

	const QString fullItem = u"✅ 三端智能体颜色统一"_s;
	f.selectSubstring(fullItem);
	QCOMPARE(f.prose->property("selectedText").toString(), fullItem);

	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), fullItem);
	QVERIFY(!QGuiApplication::clipboard()->text().startsWith(u'\n'));

	const QString partial = u"三端智能体"_s;
	f.selectSubstring(partial);
	QCOMPARE(f.prose->property("selectedText").toString(), partial);

	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QVERIFY(QMetaObject::invokeMethod(f.prose, "copySelection"));
	QCOMPARE(QGuiApplication::clipboard()->text(), partial);

	QVERIFY(QMetaObject::invokeMethod(f.prose, "deselect"));
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QVERIFY(QMetaObject::invokeMethod(f.prose, "copySelection"));
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), u"sentinel"_s);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::unorderedListItemCopyHasNoLeadingNewline()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("markdownSource", u"- item one\n- ✅ 项目二"_s);
	f.flush();

	const QString partial = u"项目二"_s;
	f.selectSubstring(partial);
	QCOMPARE(f.prose->property("selectedText").toString(), partial);

	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), partial);
	QVERIFY(!QGuiApplication::clipboard()->text().startsWith(u'\n'));

	const QString fullItem = u"✅ 项目二"_s;
	f.selectSubstring(fullItem);
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), fullItem);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::extendedTaskDecorations()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	auto* markdown = f.prose->findChild<MarkdownDocument*>();
	QVERIFY(markdown);
	const auto marks = [&] { return f.delegates(u"taskDecoration"_s); };
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setDarkTheme", Q_ARG(QVariant, false)));
	const QString intro = u"wrap this long paragraph before the tasks "_s.repeated(3).trimmed();
	const QString prefix = intro + u"\n\n- [ ] todo\n- [~] "_s;
	f.prose->setProperty("streaming", true);
	f.prose->setProperty("markdownSource", prefix);
	f.flush();
	QVERIFY(f.doc->toPlainText().endsWith(u"[~]"));
	QVERIFY(markdown->taskDecorations().isEmpty());
	const QString source = prefix + u"**中文**\n- [X] done\n- [-] stop"_s;
	f.prose->setProperty("markdownSource", source);
	QTRY_COMPARE(marks().size(), 2);
	const auto data = markdown->taskDecorations();
	QCOMPARE(data.size(), 2);
	const auto progress = data.first().toMap();
	const auto cancelled = data.last().toMap();
	QCOMPARE(progress.value(u"state"_s).toString(), u"in_progress"_s);
	QCOMPARE(cancelled.value(u"state"_s).toString(), u"cancelled"_s);
	QCOMPARE(progress.value(u"position"_s).toInt(), f.doc->findBlockByNumber(2).position());
	QCOMPARE(cancelled.value(u"position"_s).toInt(), f.doc->findBlockByNumber(4).position());
	QVERIFY(marks().first()->width() > 0 && marks().first()->height() > 0);
	QCOMPARE(marks().first()->width(), progress.value(u"width"_s).toReal() / 2);
	QVERIFY(marks().last()->width() > marks().last()->height());
	QVERIFY(!marks().first()->activeFocusOnTab());
	const auto light = marks().first()->property("color").value<QColor>();
	QCOMPARE(light, f.prose->property("color").value<QColor>());
	const qreal initialY = marks().first()->y();
	f.prose->setWidth(160);
	QTRY_VERIFY(marks().size() == 2 && marks().first()->y() > initialY);
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setDarkTheme", Q_ARG(QVariant, true)));
	QTRY_VERIFY(marks().size() == 2 && marks().first()->property("color").value<QColor>() != light);
	QCOMPARE(marks().first()->property("color").value<QColor>(), f.prose->property("color").value<QColor>());
	QVERIFY(QMetaObject::invokeMethod(f.prose, "selectAll"));
	QVERIFY(QMetaObject::invokeMethod(f.prose, "copySelection"));
	QCOMPARE(QGuiApplication::clipboard()->text(), intro + u"\ntodo\n中文\ndone\nstop"_s);
	f.prose->setProperty("markdownSource", source + u"\n\n- [~] more"_s);
	QTRY_COMPARE(marks().size(), 3);
	f.prose->setProperty("markdownSource", u"- [-] replacement"_s);
	QTRY_COMPARE(marks().size(), 1);
	QCOMPARE(markdown->taskDecorations().first().toMap().value(u"position"_s).toInt(), 0);
	markdown->setEnabled(false);
	QTRY_VERIFY(marks().isEmpty());
	markdown->setEnabled(true);
	QTRY_COMPARE(marks().size(), 1);
	auto* document = markdown->document();
	markdown->setDevicePixelRatio(1.5);
	markdown->setDocument(nullptr);
	QTRY_VERIFY(marks().isEmpty());
	markdown->setDocument(document);
	QTRY_COMPARE(marks().size(), 1);
	f.prose->setProperty("markdownSource", u"- [~] العربية"_s);
	QTRY_VERIFY(marks().size() == 1 && marks().first()->property("progress").toBool());
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setUiScale", Q_ARG(QVariant, 2.0)));
	QTRY_VERIFY(marks().size() == 1 && marks().first()->width() > 0);
	QCOMPARE(markdown->copyText(0, f.doc->characterCount() - 1), u"العربية"_s);
	QVERIFY(f.warningSpy->isEmpty());
}

void TestProseText::taskDecorationFollowsFirstLineBaseline()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	auto* markdown = f.prose->findChild<MarkdownDocument*>();
	QVERIFY(markdown);
	const auto marks = [&] { return f.delegates(u"taskDecoration"_s); };

	f.prose->setProperty("markdownSource", u"- [~] a\n- [~] a X"_s);
	QTRY_COMPARE(marks().size(), 2);
	QCOMPARE(markdown->taskDecorations().size(), 2);

	QTextBlock normalBlock = f.doc->findBlockByNumber(0);
	QTextBlock tallBlock = f.doc->findBlockByNumber(1);
	QVERIFY(normalBlock.isValid() && tallBlock.isValid());
	QVERIFY(normalBlock.layout() && normalBlock.layout()->lineCount() == 1);
	QCOMPARE(tallBlock.charFormat().font(), normalBlock.charFormat().font());

	const qreal initialAscent = normalBlock.layout()->lineAt(0).ascent();
	const qreal dyBefore = markdown->taskDecorations().last().toMap().value(u"dy"_s).toReal();

	QTextCursor cursor(tallBlock);
	cursor.setPosition(tallBlock.position() + 2);
	cursor.movePosition(QTextCursor::EndOfBlock, QTextCursor::KeepAnchor);
	QCOMPARE(cursor.selectedText(), u"X"_s);
	QTextCharFormat large;
	large.setProperty(QTextFormat::FontPixelSize, std::max(48, static_cast<int>(std::ceil(initialAscent * 4.0))));
	cursor.mergeCharFormat(large);
	f.flush();

	normalBlock = f.doc->findBlockByNumber(0);
	tallBlock = f.doc->findBlockByNumber(1);
	QCOMPARE(tallBlock.charFormat().font(), normalBlock.charFormat().font());
	QTRY_VERIFY(normalBlock.layout() && normalBlock.layout()->lineCount() == 1
	            && tallBlock.layout() && tallBlock.layout()->lineCount() == 1
	            && tallBlock.layout()->lineAt(0).ascent() > normalBlock.layout()->lineAt(0).ascent() + 10.0);

	const qreal normalAscent = normalBlock.layout()->lineAt(0).ascent();
	const qreal tallAscent = tallBlock.layout()->lineAt(0).ascent();
	const qreal ascentDelta = tallAscent - normalAscent;

#if QT_VERSION >= QT_VERSION_CHECK(6, 12, 0)
	QTRY_VERIFY(markdown->taskDecorations().size() == 2
	            && markdown->taskDecorations().last().toMap().value(u"dy"_s).toReal() > dyBefore + 5.0);
#else
	Q_UNUSED(dyBefore);
	f.flush();
	QCOMPARE(markdown->taskDecorations().size(), 2);
#endif

	const auto data = markdown->taskDecorations();
	const qreal dyNormal = data.first().toMap().value(u"dy"_s).toReal();
	const qreal dyTall = data.last().toMap().value(u"dy"_s).toReal();
	QVERIFY(dyNormal < normalAscent);
	QVERIFY(dyTall < tallAscent);
#if QT_VERSION >= QT_VERSION_CHECK(6, 12, 0)
	QVERIFY2(std::abs((dyTall - dyNormal) - ascentDelta) <= 1.1,
	         qPrintable(u"dyTall=%1 dyNormal=%2 ascentDelta=%3"_s.arg(dyTall).arg(dyNormal).arg(ascentDelta)));
#else
	Q_UNUSED(ascentDelta);
	QVERIFY2(std::abs(dyTall - dyNormal) <= 1.1,
	         qPrintable(u"dyTall=%1 dyNormal=%2"_s.arg(dyTall).arg(dyNormal)));
#endif
	QVERIFY(f.warningSpy->isEmpty());
}

void TestProseText::embeddedCodeScrollsIndependently()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	auto* markdown = f.prose->findChild<MarkdownDocument*>();
	QVERIFY(markdown);
	f.prose->setWidth(180);
	const auto views = [&] { return f.delegates(u"embeddedCodeViewport"_s); };
	const QString intro = u"body with inline code and enough words to wrap onto another line"_s;
	const QString first = u"abc\t"_s + QString(48, u'X') + u"中文\n\n\tend"_s;
	const QString second = u"second"_s + QString(48, u'Y');
	const QString source = intro + u"\n\n> ```\n> "_s + QString(first).replace(u'\n', u"\n> "_s)
	                       + u"\n> ```\n\n- item\n\n  ~~~\n  "_s + second + u"\n  ~~~\n\nafter"_s;
	f.prose->setProperty("streaming", true);
	f.prose->setProperty("markdownSource", source);
	QTRY_COMPARE(views().size(), 2);
	QCOMPARE(markdown->codeBlocks().size(), 2);
	const int oldId = markdown->codeBlocks().first().toMap().value(u"id"_s).toInt();
	auto* left = views().first();
	auto* right = views().last();
	QTRY_VERIFY(left->x() > 0 && right->x() > 0);
	QTRY_VERIFY(left->property("contentWidth").toReal() > left->width());
	QTRY_VERIFY(right->property("contentWidth").toReal() > right->width());
	QTRY_VERIFY(right->y() >= left->y() + left->height());
	QVERIFY(f.doc->firstBlock().layout()->lineCount() > 1);
	QVERIFY(f.prose->property("contentWidth").toReal() <= f.prose->width() + 1);
	QList<QQuickItem*> editors;
	for(auto* viewport : views())
	{
		auto* editor = viewport->property("editor").value<QQuickItem*>();
		QVERIFY(editor);
		editors.append(editor);
		auto* text = editor->property("textDocument").value<QQuickTextDocument*>();
		QVERIFY(text);
		for(auto block = text->textDocument()->begin(); block.isValid(); block = block.next())
		{
			QCOMPARE(block.layout()->lineCount(), 1);
		}
	}
	QCOMPARE(editors.first()->property("text").toString(), first);
	QCOMPARE(editors.last()->property("text").toString(), second);
	editors.first()->forceActiveFocus();
	QTest::keyClick(&f.window, Qt::Key_Right);
	QTRY_VERIFY(left->property("contentX").toReal() > 0);
	QCOMPARE(right->property("contentX").toReal(), 0.0);
	left->setProperty("contentX", 0.0);
	QVERIFY(QMetaObject::invokeMethod(editors.first(), "selectAll"));
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), first);

	// Begin and end *inside* different code editors. Check both drag directions.
	QRectF a;
	QRectF b;
	QVERIFY(QMetaObject::invokeMethod(editors.first(), "positionToRectangle", Q_RETURN_ARG(QRectF, a), Q_ARG(int, 2)));
	QVERIFY(QMetaObject::invokeMethod(editors.last(), "positionToRectangle", Q_RETURN_ARG(QRectF, b), Q_ARG(int, 3)));
	const auto from = editors.first()->mapToScene(a.center()).toPoint();
	const auto to = editors.last()->mapToScene(b.center()).toPoint();
	const QString partial = first.mid(2) + u"\nitem\n"_s + second.left(3);
	for(const bool backwards : {false, true})
	{
		QTest::mousePress(&f.window, Qt::LeftButton, {}, backwards ? to : from);
		QTest::mouseMove(&f.window, backwards ? from : to);
		QTest::mouseRelease(&f.window, Qt::LeftButton, {}, backwards ? from : to);
		QTRY_VERIFY(f.prose->hasActiveFocus());
		QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
		QCOMPARE(QGuiApplication::clipboard()->text(), partial);
	}
	QRectF c;
	QVERIFY(QMetaObject::invokeMethod(f.prose, "positionToRectangle", Q_RETURN_ARG(QRectF, c), Q_ARG(int, 3)));
	QTest::mousePress(&f.window, Qt::LeftButton, {}, c.center().toPoint());
	QTest::mouseMove(&f.window, from);
	QTest::mouseRelease(&f.window, Qt::LeftButton, {}, from);
	QTRY_VERIFY(editors.first()->property("selectedText").toString() == first.left(2));
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), intro.mid(3) + u'\n' + first.left(2));
	QVERIFY(QMetaObject::invokeMethod(f.prose, "selectAll"));
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), intro + u'\n' + first + u"\nitem\n"_s + second + u"\nafter"_s);
	f.prose->setProperty("markdownSource", source + u"\n\nmore"_s);
	f.flush();
	QCOMPARE(markdown->codeBlocks().first().toMap().value(u"id"_s).toInt(), oldId);
	f.prose->setWidth(2000);
	QTRY_VERIFY(!left->property("interactive").toBool() && !right->property("interactive").toBool());
	QTRY_COMPARE(left->property("contentX").toReal(), 0.0);
	f.prose->setProperty("markdownSource", u"    replacement"_s);
	QTRY_COMPARE(views().size(), 1);
	QCOMPARE(markdown->copyText(0, 1), u"replacement"_s);
	const auto before = f.doc->firstBlock().blockFormat().lineHeight();
	markdown->setCodeHeight(oldId, 900);
	QCOMPARE(f.doc->firstBlock().blockFormat().lineHeight(), before);
	f.prose->setProperty("markdownSource", u"ordinary `inline`"_s);
	QTRY_VERIFY(views().isEmpty());
	QVERIFY(f.warningSpy->isEmpty());
}

void TestProseText::embeddedLayoutFollowsReplacements()
{
	refgui::math::MathService service;
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml, &service));
	auto* provider = new PreviewProvider;
	f.engine->addImageProvider(u"chatimage"_s, provider);
	auto* markdown = f.prose->findChild<MarkdownDocument*>();
	QVERIFY(markdown);
	f.prose->setProperty("imageContext", QVariantMap{{u"sessionId"_s, u"s"_s}, {u"messageId"_s, u"m"_s}, {u"partIndex"_s, 0}});
	f.prose->setProperty("markdownSource", u"$x^2$\n\n![one](abc)\n\n- [~] task\n\n> ```\n> \tcode\n> ```\n\n![two](abc)"_s);
	const auto views = [&] { return f.delegates(u"embeddedCodeViewport"_s); };
	const auto marks = [&] { return f.delegates(u"taskDecoration"_s); };
	QTRY_COMPARE(views().size(), 1);
	QTRY_COMPARE(marks().size(), 1);
	if(service.isAvailable())
	{
		QTRY_VERIFY_WITH_TIMEOUT(findFirstImageFormat(f.doc).has_value(), MathWaitTimeoutMs);
	}
	QTRY_COMPARE(provider->requests.size(), 1);
	const qreal codeY = views().first()->y();
	const qreal taskY = marks().first()->y();
	provider->requests.first()->complete();
	QTRY_VERIFY(views().size() == 1 && views().first()->y() > codeY);
	QTRY_VERIFY(marks().size() == 1 && marks().first()->y() > taskY);
	const int pos = markdown->codeBlocks().first().toMap().value(u"position"_s).toInt();
	QCOMPARE(f.doc->characterAt(pos), QChar(u'\u200B'));
	QCOMPARE(markdown->copyText(pos, pos + 1), u"\tcode"_s);
	QVERIFY(QMetaObject::invokeMethod(f.prose, "selectAll"));
	QVERIFY(QMetaObject::invokeMethod(f.prose, "copySelection"));
	QVERIFY(QGuiApplication::clipboard()->text().endsWith(u"\none\ntask\n\tcode\ntwo"));
	QVERIFY(f.warningSpy->isEmpty());
}

void TestProseText::bmpAndNonBmpEmojiSelectionAndCopy()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("markdownSource", u"- ✅ BMP\n- ✅\uFE0F VS16\n- 🚀 non-BMP 🚀 end"_s);
	f.flush();

	const QStringList samples = {
		u"✅ BMP"_s,
		u"✅\uFE0F VS16"_s,
		u"🚀 non-BMP 🚀"_s,
	};
	for(const QString& sample : samples)
	{
		f.selectSubstring(sample);
		QCOMPARE(f.prose->property("selectedText").toString(), sample);
		QGuiApplication::clipboard()->setText(u"sentinel"_s);
		QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
		QCOMPARE(QGuiApplication::clipboard()->text(), sample);
	}
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::multiParagraphCopyNormalizesParagraphSeparator()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("markdownSource", u"1. alpha\n2. beta\n\npara one\n\npara two"_s);
	f.flush();

	const QString plain = f.doc->toPlainText();
	const int start = static_cast<int>(plain.indexOf(u"alpha"_s));
	const int end = static_cast<int>(plain.indexOf(u"para one"_s)) + static_cast<int>(u"para one"_s.size());
	QVERIFY(start >= 0 && end > start);
	QVERIFY(QMetaObject::invokeMethod(f.prose, "select", Q_ARG(int, start), Q_ARG(int, end)));
	QVERIFY(f.prose->property("selectedText").toString().contains(QChar(0x2029)));

	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	const QString copied = QGuiApplication::clipboard()->text();
	QCOMPARE(copied, u"alpha\nbeta\npara one"_s);
	QVERIFY(!copied.startsWith(u'\n'));
	QVERIFY(!copied.contains(QChar(0x2029)));

	QVERIFY(QMetaObject::invokeMethod(f.prose, "selectAll"));
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), u"alpha\nbeta\npara one\npara two"_s);

	f.prose->setProperty("markdownSource", u"line1  \nline2"_s);
	f.flush();
	QVERIFY(QMetaObject::invokeMethod(f.prose, "selectAll"));
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	const QString softBreakCopied = QGuiApplication::clipboard()->text();
	QCOMPARE(softBreakCopied, u"line1\nline2"_s);
	QVERIFY(!softBreakCopied.contains(QChar(0x2028)));
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::plainTextCopyUnchanged()
{
	ProseFixture f;
	QVERIFY(f.create(PlainProseQml));
	f.prose->setProperty("text", u"1. alpha\n2. ✅ 三端智能体颜色统一\n- 🚀 item"_s);

	const QString sample = u"✅ 三端智能体"_s;
	f.selectSubstring(sample);
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), sample);

	const QString multiLine = u"alpha\n2. ✅"_s;
	f.selectSubstring(multiLine);
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), multiLine);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::inlineMathRasterizesAtLeast2xAndAlignsFormatToDevicePixels()
{
	refgui::math::MathService service;
	if(!service.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml, &service));
	QVERIFY(f.prose->property("effectiveDpr").toReal() >= 1.0);
	const QString markdown = u"Inline $\\frac{a+b}{c}$ math"_s;
	f.prose->setProperty("markdownSource", markdown);

	std::optional<QTextImageFormat> imgFmt;
	QTRY_VERIFY_WITH_TIMEOUT((imgFmt = findFirstImageFormat(f.doc)).has_value(), MathWaitTimeoutMs);

	const qreal baseExpectedDpr = std::max<qreal>(2.0, f.prose->property("effectiveDpr").toReal());
	const QVariant baseRes = f.doc->resource(QTextDocument::ImageResource, QUrl(imgFmt->name()));
	QVERIFY(baseRes.canConvert<QImage>());
	const QImage baseImg = baseRes.value<QImage>();
	QVERIFY(!baseImg.isNull());
	QVERIFY(baseImg.devicePixelRatio() >= 2.0);
	QCOMPARE(baseImg.devicePixelRatio(), baseExpectedDpr);
	QCOMPARE(imgFmt->width(), static_cast<qreal>(baseImg.width()) / baseExpectedDpr);
	QCOMPARE(imgFmt->height(), static_cast<qreal>(baseImg.height()) / baseExpectedDpr);

	const QString firstResName = imgFmt->name();
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setUiScale", Q_ARG(QVariant, 2.5)));
	const qreal scaledExpectedDpr = std::max<qreal>(2.0, f.prose->property("effectiveDpr").toReal());
	QVERIFY(scaledExpectedDpr >= 2.5);

	std::optional<QTextImageFormat> scaledFmt;
	QTRY_VERIFY_WITH_TIMEOUT(
		(scaledFmt = findFirstImageFormat(f.doc)).has_value() && scaledFmt->name() != firstResName,
		MathWaitTimeoutMs);
	const QVariant scaledRes = f.doc->resource(QTextDocument::ImageResource, QUrl(scaledFmt->name()));
	QVERIFY(scaledRes.canConvert<QImage>());
	const QImage scaledImg = scaledRes.value<QImage>();
	QVERIFY(!scaledImg.isNull());
	QCOMPARE(scaledImg.devicePixelRatio(), scaledExpectedDpr);
	QCOMPARE(scaledFmt->width(), static_cast<qreal>(scaledImg.width()) / scaledExpectedDpr);
	QCOMPARE(scaledFmt->height(), static_cast<qreal>(scaledImg.height()) / scaledExpectedDpr);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::cjkFriendlyEmphasisRendersAndCopiesCleanly()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));

	const QString raw1 = u"想要**“除浏览器外一切照常自动打开”**且不想被更新覆盖"_s;
	f.prose->setProperty("markdownSource", raw1);
	f.flush();

	const QString expected1 = u"想要“除浏览器外一切照常自动打开”且不想被更新覆盖"_s;
	QCOMPARE(f.doc->toPlainText(), expected1);
	QVERIFY(!f.doc->toPlainText().contains(CjkEmphasisSentinel));
	QVERIFY(hasWeightOver(f.doc, u"想要"_s, false));
	QVERIFY(hasWeightOver(f.doc, u"“除浏览器外一切照常自动打开”"_s, true));
	QVERIFY(hasWeightOver(f.doc, u"且不想被更新覆盖"_s, false));

	const QString quoteSpan = u"“除浏览器外一切照常自动打开”"_s;
	f.selectSubstring(quoteSpan);
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), quoteSpan);
	QVERIFY(!QGuiApplication::clipboard()->text().contains(CjkEmphasisSentinel));

	QVERIFY(QMetaObject::invokeMethod(f.prose, "selectAll"));
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QTest::keyClick(&f.window, Qt::Key_C, Qt::ControlModifier);
	QCOMPARE(QGuiApplication::clipboard()->text(), expected1);

	const QString raw2 = u"想要**“一”**和**“二”**吗"_s;
	f.prose->setProperty("markdownSource", raw2);
	f.flush();
	QCOMPARE(f.doc->toPlainText(), u"想要“一”和“二”吗"_s);
	QVERIFY(!f.doc->toPlainText().contains(CjkEmphasisSentinel));
	QVERIFY(hasWeightOver(f.doc, u"“一”"_s, true));
	QVERIFY(hasWeightOver(f.doc, u"和"_s, false));
	QVERIFY(hasWeightOver(f.doc, u"“二”"_s, true));
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::cjkFriendlyEmphasisCleansWhileStreamingAndRespectsPlainAndSentinel()
{
	{
		ProseFixture f;
		QVERIFY(f.create(MarkdownProseQml));
		f.prose->setProperty("streaming", true);
		const QString raw = u"想要**“流式”**测试"_s;
		f.prose->setProperty("markdownSource", raw);
		f.flush();
		QCOMPARE(f.doc->toPlainText(), u"想要“流式”测试"_s);
		QVERIFY(!f.doc->toPlainText().contains(CjkEmphasisSentinel));
		QVERIFY(hasWeightOver(f.doc, u"“流式”"_s, true));
		QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
	}
	{
		ProseFixture f;
		QVERIFY(f.create(PlainProseQml));
		const QString plainWithSentinel = u"原样"_s + CjkEmphasisSentinel + u"文本"_s;
		f.prose->setProperty("text", plainWithSentinel);
		QCOMPARE(f.doc->toPlainText(), plainWithSentinel);
		QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
	}
	{
		ProseFixture f;
		QVERIFY(f.create(MarkdownProseQml));
		const QString rawWithSentinel = u"想要**“一”**"_s + CjkEmphasisSentinel + u"吗"_s;
		f.prose->setProperty("markdownSource", rawWithSentinel);
		f.flush();
		QVERIFY(f.doc->toPlainText().contains(CjkEmphasisSentinel));
		QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
	}
}

void TestProseText::cjkFriendlyBoldAndInlineMathCooperate()
{
	refgui::math::MathService service;
	if(!service.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml, &service));
	const QString markdown = u"想要**“$x^2$”**吗"_s;
	f.prose->setProperty("markdownSource", markdown);

	std::optional<QTextImageFormat> imgFmt;
	QTRY_VERIFY_WITH_TIMEOUT((imgFmt = findFirstImageFormat(f.doc)).has_value(), MathWaitTimeoutMs);
	const QString plain = f.doc->toPlainText();
	QVERIFY(!plain.contains(CjkEmphasisSentinel));
	QCOMPARE(plain, u"想要“\uFFFC”吗"_s);
	QVERIFY(hasWeightOver(f.doc, u"想要"_s, false));
	QVERIFY(hasWeightOver(f.doc, u"“"_s, true));
	QVERIFY(hasWeightOver(f.doc, u"”"_s, true));
	QVERIFY(hasWeightOver(f.doc, u"吗"_s, false));
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::headingCodeSpanInProseText()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("markdownSource", u"# Heading `code`"_s);
	f.flush();

	const QString plain = f.doc->toPlainText();
	const qsizetype codePos = plain.indexOf(u"code"_s);
	QVERIFY(codePos >= 0);
	QTextCharFormat fmt;
	for(auto it = f.doc->firstBlock().begin(); !it.atEnd(); ++it)
	{
		const QTextFragment frag = it.fragment();
		if(frag.position() <= codePos && codePos < frag.position() + frag.length())
		{
			fmt = frag.charFormat();
			break;
		}
	}
	QCOMPARE(fmt.fontWeight(), QFont::Bold);
	QCOMPARE(fmt.intProperty(QTextFormat::FontSizeAdjustment), 3);
	QVERIFY(fmt.fontFixedPitch());
	QVERIFY(fmt.background().style() != Qt::NoBrush);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::streamingCommittedInlineMathRenders()
{
	refgui::math::MathService service;
	if(!service.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml, &service));
	f.prose->setProperty("streaming", true);
	f.prose->setProperty("markdownSource", u"a $x$\n\nb"_s);

	std::optional<QTextImageFormat> imgFmt;
	QTRY_VERIFY_WITH_TIMEOUT((imgFmt = findFirstImageFormat(f.doc)).has_value(), MathWaitTimeoutMs);
	QVERIFY(f.prose->property("streaming").toBool());
	QVERIFY(f.doc->toPlainText().endsWith(u"b"_s));
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::committedMathAtBlockEndSurvivesTailInsert()
{
	refgui::math::MathService service;
	if(!service.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml, &service));
	f.prose->setProperty("streaming", true);
	f.prose->setProperty("markdownSource", u"a $x$\n\nb"_s);
	QTRY_VERIFY_WITH_TIMEOUT(findFirstImageFormat(f.doc).has_value(), MathWaitTimeoutMs);

	f.prose->setProperty("markdownSource", u"a $x$\n\nb\n\nc"_s);
	f.flush();
	QCOMPARE(f.doc->blockCount(), 3);
	QVERIFY(f.doc->findBlockByNumber(0).text().contains(QChar::ObjectReplacementCharacter));
	QCOMPARE(f.doc->findBlockByNumber(1).text(), u"b"_s);
	QCOMPARE(f.doc->findBlockByNumber(2).text(), u"c"_s);
	QVERIFY(f.doc->toPlainText().endsWith(u"c"_s));
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::headingMathKeepsSizeAfterRekey()
{
	refgui::math::MathService service;
	if(!service.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml, &service));
	f.prose->setProperty("markdownSource", u"# $x$"_s);

	std::optional<QTextImageFormat> firstFmt;
	QTRY_VERIFY_WITH_TIMEOUT((firstFmt = findFirstImageFormat(f.doc)).has_value(), MathWaitTimeoutMs);
	const int bodyPx = f.prose->property("font").value<QFont>().pixelSize();
	QVERIFY(bodyPx > 0);
	constexpr qreal Heading1FontScale = 2.0; // FontSizeAdjustment = 3
	const qreal headingPx = static_cast<qreal>(bodyPx) * Heading1FontScale;
	QCOMPARE(firstFmt->intProperty(QTextFormat::FontSizeAdjustment), 3);
	const QString fgHex1 = f.prose->property("color").value<QColor>().name(QColor::HexRgb);
	const QString headingKey1 = service.keyFor(u"x"_s, fgHex1, headingPx, false);
	const QString bodyKey1 = service.keyFor(u"x"_s, fgHex1, static_cast<qreal>(bodyPx), false);
	QVERIFY(firstFmt->name().contains(headingKey1));
	QVERIFY(!firstFmt->name().contains(bodyKey1));
	QVERIFY(service.lookupCached(headingKey1).has_value() && service.lookupCached(headingKey1)->ok);
	QVERIFY(!service.lookupCached(bodyKey1).has_value());

	const QColor nextColor(u"#123456"_s);
	f.prose->setProperty("color", nextColor);
	std::optional<QTextImageFormat> secondFmt;
	QTRY_VERIFY_WITH_TIMEOUT(
		(secondFmt = findFirstImageFormat(f.doc)).has_value() && secondFmt->name() != firstFmt->name(),
		MathWaitTimeoutMs);
	QCOMPARE(secondFmt->intProperty(QTextFormat::FontSizeAdjustment), 3);
	const QString nextFgHex = nextColor.name(QColor::HexRgb);
	const QString headingKey2 = service.keyFor(u"x"_s, nextFgHex, headingPx, false);
	const QString bodyKey2 = service.keyFor(u"x"_s, nextFgHex, static_cast<qreal>(bodyPx), false);
	QVERIFY(secondFmt->name().contains(headingKey2));
	QVERIFY(!secondFmt->name().contains(bodyKey2));
	QVERIFY(service.lookupCached(headingKey2).has_value() && service.lookupCached(headingKey2)->ok);
	QVERIFY(!service.lookupCached(bodyKey2).has_value());

	QVERIFY(QMetaObject::invokeMethod(f.prose, "setUiScale", Q_ARG(QVariant, 2.5)));
	std::optional<QTextImageFormat> thirdFmt;
	QTRY_VERIFY_WITH_TIMEOUT(
		(thirdFmt = findFirstImageFormat(f.doc)).has_value() && thirdFmt->name() != secondFmt->name(),
		MathWaitTimeoutMs);
	QCOMPARE(thirdFmt->intProperty(QTextFormat::FontSizeAdjustment), 3);
	QVERIFY(thirdFmt->name().contains(headingKey2));
	QVERIFY(!thirdFmt->name().contains(bodyKey2));
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::selectionSurvivesTailAppend()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("streaming", true);
	f.prose->setProperty("markdownSource", u"one\n\ntwo"_s);
	f.flush();
	f.selectSubstring(u"one"_s);
	const int selStart = f.prose->property("selectionStart").toInt();
	const int selEnd = f.prose->property("selectionEnd").toInt();
	const QString selText = f.prose->property("selectedText").toString();
	QCOMPARE(selText, u"one"_s);

	f.prose->setProperty("markdownSource", u"one\n\ntwo\n\nmore"_s);
	f.flush();
	QCOMPARE(f.prose->property("selectionStart").toInt(), selStart);
	QCOMPARE(f.prose->property("selectionEnd").toInt(), selEnd);
	QCOMPARE(f.prose->property("selectedText").toString(), selText);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::caretFollowsEnd()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("streaming", true);
	f.prose->setProperty("markdownSource", u"first paragraph"_s);
	f.flush();
	const int len1 = f.prose->property("length").toInt();
	QRectF rect1;
	QVERIFY(QMetaObject::invokeMethod(f.prose, "positionToRectangle", Q_RETURN_ARG(QRectF, rect1), Q_ARG(int, len1)));

	f.prose->setProperty("markdownSource", u"first paragraph\n\nsecond paragraph"_s);
	f.flush();
	const int len2 = f.prose->property("length").toInt();
	QRectF rect2;
	QVERIFY(QMetaObject::invokeMethod(f.prose, "positionToRectangle", Q_RETURN_ARG(QRectF, rect2), Q_ARG(int, len2)));
	QVERIFY(len2 > len1);
	QVERIFY(rect2 != rect1);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::noUndoGrowth()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("streaming", true);
	QString source;
	for(int i = 0; i < 50; ++i)
	{
		source += u"paragraph %1\n\n"_s.arg(i);
		f.prose->setProperty("markdownSource", source);
		f.flush();
	}
	QCOMPARE(f.doc->availableUndoSteps(), 0);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::mathImageDoesNotCorruptTail()
{
	refgui::math::MathService service;
	if(!service.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml, &service));
	f.prose->setProperty("streaming", true);
	f.prose->setProperty("markdownSource", u"head $x^2$ end\n\ntail"_s);
	QTRY_VERIFY_WITH_TIMEOUT(findFirstImageFormat(f.doc).has_value(), MathWaitTimeoutMs);

	f.prose->setProperty("markdownSource", u"head $x^2$ end\n\ntail updated\n\nfinal"_s);
	f.flush();
	QVERIFY(f.doc->toPlainText().endsWith(u"tail updated\nfinal"_s));
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::themeChangeReimports()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setDarkTheme", Q_ARG(QVariant, false)));
	f.prose->setProperty("markdownSource", u"[docs](https://example.com)"_s);
	f.flush();

	const auto anchorColor = [&f]() -> QColor {
		for(auto it = f.doc->firstBlock().begin(); !it.atEnd(); ++it)
		{
			const QTextCharFormat fmt = it.fragment().charFormat();
			if(fmt.isAnchor())
			{
				return fmt.foreground().color();
			}
		}
		return {};
	};
	QCOMPARE(anchorColor(), QColor(u"#356889"_s));
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setDarkTheme", Q_ARG(QVariant, true)));
	f.flush();
	QCOMPARE(anchorColor(), QColor(u"#7aa2f7"_s));
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::trailingCharsAfterStreamingEndsStayInSameBlock()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("streaming", true);

	QString source = u"- 第一项\n- 第二项\n\n并重跑 Flyway 双跑和全"_s;
	f.prose->setProperty("markdownSource", source);
	f.flush();
	QCOMPARE(f.doc->blockCount(), 3);
	QCOMPARE(f.doc->findBlockByNumber(2).text(), u"并重跑 Flyway 双跑和全"_s);

	f.prose->setProperty("streaming", false);
	f.flush();
	QCOMPARE(f.doc->blockCount(), 3);

	const QString suffix = u"量单测。"_s;
	for(const QChar ch : suffix)
	{
		source += ch;
		f.prose->setProperty("markdownSource", source);
		f.flush();
		QCOMPARE(f.doc->blockCount(), 3);
	}
	QCOMPARE(f.doc->findBlockByNumber(2).text(), u"并重跑 Flyway 双跑和全量单测。"_s);

	const QString nextParagraph = u"\n\n新段"_s;
	for(const QChar ch : nextParagraph)
	{
		source += ch;
		f.prose->setProperty("markdownSource", source);
		f.flush();
	}
	QCOMPARE(f.doc->blockCount(), 4);
	QCOMPARE(f.doc->findBlockByNumber(2).text(), u"并重跑 Flyway 双跑和全量单测。"_s);
	QCOMPARE(f.doc->findBlockByNumber(3).text(), u"新段"_s);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::tailInlineMathRendersAfterStreamingEndsAndAppendsCleanly()
{
	refgui::math::MathService service;
	if(!service.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml, &service));
	f.prose->setProperty("streaming", true);
	QString source = u"- 列表项\n\n尾段 $x^2$"_s;
	f.prose->setProperty("markdownSource", source);
	f.flush();
	QCOMPARE(f.doc->blockCount(), 2);
	QVERIFY(!findFirstImageFormat(f.doc).has_value());

	f.prose->setProperty("streaming", false);
	QTRY_VERIFY_WITH_TIMEOUT(findFirstImageFormat(f.doc).has_value(), MathWaitTimeoutMs);
	QCOMPARE(f.doc->blockCount(), 2);
	QCOMPARE(f.doc->findBlockByNumber(1).text(), u"尾段 \uFFFC"_s);

	const QString tailChars = u" 后字"_s;
	for(const QChar ch : tailChars)
	{
		source += ch;
		f.prose->setProperty("markdownSource", source);
		f.flush();
		QCOMPARE(f.doc->blockCount(), 2);
	}
	QVERIFY(findFirstImageFormat(f.doc).has_value());
	QCOMPARE(f.doc->findBlockByNumber(1).text(), u"尾段 \uFFFC 后字"_s);

	const QString nextParagraph = u"\n\n新段"_s;
	for(const QChar ch : nextParagraph)
	{
		source += ch;
		f.prose->setProperty("markdownSource", source);
		f.flush();
	}
	QCOMPARE(f.doc->blockCount(), 3);
	QVERIFY(findFirstImageFormat(f.doc).has_value());
	QCOMPARE(f.doc->findBlockByNumber(0).text(), u"列表项"_s);
	QCOMPARE(f.doc->findBlockByNumber(1).text(), u"尾段 \uFFFC 后字"_s);
	QCOMPARE(f.doc->findBlockByNumber(2).text(), u"新段"_s);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::linkReferenceDefinitionResolvesAcrossBlocksWhenStreamingEnds()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("streaming", true);
	f.prose->setProperty("markdownSource", u"see [ref]\n\nnext"_s);
	f.flush();
	QCOMPARE(f.doc->blockCount(), 2);

	f.prose->setProperty("markdownSource", u"see [ref]\n\nnext\n\n[ref]: https://example.com"_s);
	f.prose->setProperty("streaming", false);
	f.flush();

	bool foundAnchor = false;
	const QTextBlock firstBlock = f.doc->findBlockByNumber(0);
	for(QTextBlock::iterator it = firstBlock.begin(); !it.atEnd(); ++it)
	{
		const QTextCharFormat fmt = it.fragment().charFormat();
		if(fmt.isAnchor() && fmt.anchorHref() == u"https://example.com"_s)
		{
			foundAnchor = true;
			break;
		}
	}
	QVERIFY(foundAnchor);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::inlinePreviewUsesOnlyChatProvider()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	auto* provider = new PreviewProvider;
	f.engine->addImageProvider(u"chatimage"_s, provider);
	auto* markdown = f.prose->findChild<MarkdownDocument*>();
	QVERIFY(markdown);
	const QVariantMap context{{u"sessionId"_s, u"s"_s}, {u"messageId"_s, u"a:b"_s}, {u"partIndex"_s, 2}};
	f.prose->setY(WindowHeight + 5);
	f.prose->setProperty("imageContext", context);
	f.prose->setProperty("markdownSource", u"[![one](abc)](https://example.org) ![two](abc) $x$ [link](abc)"_s);
	QTest::qWait(180);
	QVERIFY(provider->keys.isEmpty());
	f.prose->setY(0);
	QTRY_COMPARE(provider->keys.size(), 1);
	QCOMPARE(provider->keys.first(), u"s/a:b:m2:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"_s);
	provider->requests.last()->error = u"preview_permission"_s;
	provider->requests.last()->complete();
	QVERIFY(f.doc->toPlainText().contains(u"Access restricted"));
	QVERIFY(!markdown->activateInlineImage(u"abc"_s));
	const auto linkFor = [&](const QString& label) {
		const QVariantList actions = markdown->imageActions();
		for(const QVariant& action : actions)
		{
			if(action.toMap().value(u"label"_s).toString() == label)
				return action.toMap().value(u"link"_s).toString();
		}
		return QString();
	};
	QVERIFY(markdown->activateInlineImage(linkFor(u"Retry"_s)));
	QTRY_COMPARE(provider->keys.size(), 2);
	QVERIFY(provider->keys.last().endsWith(u"?retry=1"));
	provider->requests.last()->complete();
	QVERIFY(findFirstImageFormat(f.doc));
	QCOMPARE(f.doc->toPlainText().count(QChar::ObjectReplacementCharacter), 2);
	QCOMPARE(markdown->copyText(0, f.doc->characterCount() - 1), u"one two x link"_s);
	QSignalSpy activated(markdown, &MarkdownDocument::imageActivated);
	QVERIFY(markdown->activateInlineImage(linkFor(u"two"_s)));
	QCOMPARE(activated.size(), 1);
	QCOMPARE(activated.first().first().toMap().value(u"name"_s).toString(), u"two"_s);
	QVERIFY(!linkFor(u"Open link"_s).isEmpty());
	const QString stale = linkFor(u"one"_s);
	f.prose->setWidth(70);
	QTRY_VERIFY(findFirstImageFormat(f.doc)->width() <= 70);
	f.prose->setProperty("markdownSource", u"![other](def)"_s);
	QTRY_COMPARE(provider->keys.size(), 3);
	f.prose->setProperty("markdownSource", u"new text"_s);
	f.flush();
	QVERIFY(provider->requests.last()->cancelled);
	provider->requests.last()->complete();
	QVERIFY(!markdown->activateInlineImage(stale));
	QCOMPARE(f.doc->toPlainText(), u"new text"_s);
	QVERIFY(f.warningSpy->isEmpty());
}

void TestProseText::cachesWebImageSources()
{
	using namespace refgui::session;
	// Exercise the real document without connecting openLink/copyAddress to external handlers.
	ProseFixture f;
	QVERIFY(f.create(QByteArrayLiteral(R"qml(
import QtQuick
import RefGui

TextEdit {
	id: editor
	width: 600
	height: 400
	textFormat: TextEdit.RichText
	readOnly: true
	MarkdownDocument { document: editor.textDocument; enabled: true }
}
)qml")));
	auto* provider = new PreviewProvider;
	f.engine->addImageProvider(u"chatimage"_s, provider);
	auto* markdown = f.prose->findChild<MarkdownDocument*>();
	QVERIFY(markdown);
	const auto useReferences = [&](const ImageReferences& refs) {
		markdown->setImageContext({{u"sessionId"_s, u"s"_s}, {u"messageId"_s, u"m"_s}, {u"partIndex"_s, 2},
		                           {u"revision"_s, refs.revision}, {u"references"_s, QVariant::fromValue(refs)}});
	};
	const auto links = [&](QStringView suffix) {
		QStringList result;
		const auto actions = markdown->imageActions();
		for(const auto& action : actions)
		{
			const QString link = action.toMap().value(u"link"_s).toString();
			if(link.endsWith(suffix))
			{
				result.append(link);
			}
		}
		return result;
	};

	const QString one = u"![][r]"_s;
	const QString many = u"![][r] "_s.repeated(1000);
	const QString base = u"https://example.invalid/"_s + QString(256 * 1024, u'x');
	const ImageReferences refs(many + u"\n\n[r]: "_s + base + u"?x=1&amp;y=%2F"_s, u"v1"_s);
	const auto indexed = imageIndex(one, refs);
	QCOMPARE(indexed.size(), 1);
	QCOMPARE(refs.stats().webAddressParses, 0);
	useReferences(refs);
	f.doc->setLayoutEnabled(false); // Skip layout, not prepareImages/writeImage, for the large paragraph.
	markdown->setSource(many);
	f.flush();
	QCOMPARE(links(u"/source").size(), 1000);
	QCOMPARE(links(u"/copy").size(), 1000);
	QCOMPARE(refs.stats().webAddressParses, 1);
	markdown->setSource(one);
	f.doc->setLayoutEnabled(true);
	markdown->setLinkColor(Qt::blue);
	QVERIFY(provider->keys.isEmpty());
	markdown->updateImageVisibility(f.prose);
	QCOMPARE(provider->keys.size(), 1);
	provider->requests.last()->complete();
	const auto before = findFirstImageFormat(f.doc);
	QVERIFY(before && before->width() > 70);
	markdown->resizeImages(70);
	const auto after = findFirstImageFormat(f.doc);
	QVERIFY(after && after->width() <= 70);
	QCOMPARE(refs.stats().webAddressParses, 1);
	QCOMPARE(refs.stats().definitionDigests, 1);

	QSignalSpy opened(markdown, &MarkdownDocument::openLink);
	QSignalSpy copied(markdown, &MarkdownDocument::copyAddress);
	QVERIFY(markdown->activateInlineImage(links(u"/source").value(0)));
	QVERIFY(markdown->activateInlineImage(links(u"/copy").value(0)));
	QCOMPARE(opened.size(), 1);
	QCOMPARE(copied.size(), 1);
	QCOMPARE(opened.first().first().toString(), base + u"?x=1&y=%2F"_s);
	QCOMPARE(copied.first().first().toString(), opened.first().first().toString());

	const ImageReferences invalid(one + u"\n\n[r]: https://user@example.invalid/x"_s, u"v2"_s);
	useReferences(invalid);
	markdown->setSource(u"![][r] ![][r]"_s);
	f.flush();
	QVERIFY(links(u"/source").isEmpty());
	QCOMPARE(links(u"/copy").size(), 2);
	QCOMPARE(invalid.stats().webAddressParses, 1);

	const ImportContext context{true, true, refs.pool};
	auto changed = indexed.first();
	changed.src[0] = u'x';
	QVERIFY(!isWebImageSource(changed, context));
	QCOMPARE(refs.stats().webAddressParses, 2);
	QVERIFY(isWebImageSource(indexed.first(), context));
	QCOMPARE(refs.stats().webAddressParses, 2);
	const auto direct = imageIndex(u"![](http://example.invalid/%zz)"_s, refs);
	QCOMPARE(direct.size(), 1);
	QVERIFY(!isWebImageSource(direct.first(), context));
	QCOMPARE(refs.stats().webAddressParses, 3);
	QVERIFY(f.warningSpy->isEmpty());
}

void TestProseText::coalescesRuntimeUpdatesAndSkipsNoopReimports()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	auto* markdown = f.prose->findChild<MarkdownDocument*>();
	QVERIFY(markdown);
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setDarkTheme", Q_ARG(QVariant, false)));
	f.prose->setProperty("markdownSource", u"[docs](https://example.com)"_s);
	f.flush();
	QCOMPARE(f.doc->toPlainText(), u"docs"_s);

	QSignalSpy contentsSpy(f.doc, &QTextDocument::contentsChanged);
	f.prose->setProperty("imageContext", QVariantMap{{u"sessionId"_s, u"s"_s}, {u"messageId"_s, u"m"_s}, {u"partIndex"_s, 0}});
	f.flush();
	QCOMPARE(contentsSpy.size(), 0);

	f.prose->setProperty("streaming", true);
	f.flush();
	f.prose->setProperty("streaming", false);
	f.flush();
	QCOMPARE(contentsSpy.size(), 0);

	const QColor originalLink = markdown->linkColor();
	markdown->setLinkColor(QColor(u"#112233"_s));
	markdown->setLinkColor(originalLink);
	f.flush();
	QCOMPARE(contentsSpy.size(), 0);

	markdown->setLinkColor(QColor(u"#112233"_s));
	f.flush();
	const qsizetype singleImportSignals = contentsSpy.size();
	QVERIFY(singleImportSignals > 0);

	contentsSpy.clear();
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setDarkTheme", Q_ARG(QVariant, true)));
	f.flush();
	QCOMPARE(contentsSpy.size(), singleImportSignals);

	contentsSpy.clear();
	f.prose->setProperty("markdownSource", u"pending after unbind"_s);
	markdown->setDocument(nullptr);
	f.flush();
	QCOMPARE(contentsSpy.size(), 0);
	QCOMPARE(f.doc->toPlainText(), u"docs"_s);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

void TestProseText::embeddedCodeKeepsStableIdAcrossThemeChangeAndAvoidsRedundantLayout()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	auto* markdown = f.prose->findChild<MarkdownDocument*>();
	QVERIFY(markdown);
	QVERIFY(QMetaObject::invokeMethod(f.prose, "setDarkTheme", Q_ARG(QVariant, false)));
	f.prose->setWidth(240);
	const auto views = [&] { return f.delegates(u"embeddedCodeViewport"_s); };
	const QString source = u"intro\n\n> ```\n> alpha1\n> alpha2\n> alpha3\n> ```\n\n- item\n\n  ~~~\n  beta1\n  beta2\n  beta3\n  ~~~\n\nafter"_s;
	f.prose->setProperty("markdownSource", source);
	QTRY_COMPARE(views().size(), 2);
	QCOMPARE(markdown->codeBlocks().size(), 2);

	const auto lineHeightAt = [&](int index) {
		const int pos = markdown->codeBlocks().at(index).toMap().value(u"position"_s).toInt();
		return f.doc->findBlock(pos).blockFormat().lineHeight();
	};
	QTRY_VERIFY(lineHeightAt(0) > 0 && lineHeightAt(1) > 0);

	const int id0 = markdown->codeBlocks().at(0).toMap().value(u"id"_s).toInt();
	const int id1 = markdown->codeBlocks().at(1).toMap().value(u"id"_s).toInt();
	const qreal height0 = lineHeightAt(0);
	const qreal height1 = lineHeightAt(1);

	QSignalSpy contentsSpy(f.doc, &QTextDocument::contentsChanged);
	markdown->setCodeHeight(id0, views().first()->height());
	QCOMPARE(contentsSpy.size(), 0);

	QVERIFY(QMetaObject::invokeMethod(f.prose, "setDarkTheme", Q_ARG(QVariant, true)));
	f.flush();
	QCOMPARE(markdown->codeBlocks().size(), 2);
	QCOMPARE(markdown->codeBlocks().at(0).toMap().value(u"id"_s).toInt(), id0);
	QCOMPARE(markdown->codeBlocks().at(1).toMap().value(u"id"_s).toInt(), id1);
	QCOMPARE(lineHeightAt(0), height0);
	QCOMPARE(lineHeightAt(1), height1);

	f.prose->setVisible(false);
	QTRY_VERIFY(views().isEmpty());
	f.prose->setVisible(true);
	QTRY_COMPARE(views().size(), 2);

	f.prose->setProperty("markdownSource", u"    line1\n    line2\n    line3"_s);
	QTRY_COMPARE(views().size(), 1);
	const int newId = markdown->codeBlocks().first().toMap().value(u"id"_s).toInt();
	QVERIFY(newId != id0 && newId != id1);
	const qreal before = f.doc->firstBlock().blockFormat().lineHeight();
	markdown->setCodeHeight(id0, 900);
	QCOMPARE(f.doc->firstBlock().blockFormat().lineHeight(), before);
	QVERIFY2(f.warningSpy->isEmpty(), "ProseText emitted unexpected QML warnings");
}

QTEST_MAIN(TestProseText)
#include "tst_prose_text.moc"
