#include "app/clipboard.h"
#include "app/inline_math_decorator.h"
#include "app/link_colorizer.h"
#include "app/system_fonts.h"
#include "math/math_image_provider.h"
#include "session/markdown_text.h"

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
#include <QSignalSpy>
#include <QTextBlock>
#include <QTextCharFormat>
#include <QTextDocument>
#include <QTextFragment>
#include <QTextImageFormat>
#include <QUrl>
#include <QtTest>

#include <algorithm>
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
	void bmpAndNonBmpEmojiSelectionAndCopy();
	void multiParagraphCopyNormalizesParagraphSeparator();
	void plainTextCopyUnchanged();
	void inlineMathRasterizesAtLeast2xAndAlignsFormatToDevicePixels();
	void cjkFriendlyEmphasisRendersAndCopiesCleanly();
	void cjkFriendlyEmphasisCleansWhileStreamingAndRespectsPlainAndSentinel();
	void cjkFriendlyBoldAndInlineMathCooperate();
};

void TestProseText::initTestCase()
{
	QQuickStyle::setStyle(u"Basic"_s);
}

void TestProseText::orderedListItemCopyHasNoLeadingNewline()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("text", u"1. alpha\n2. ✅ 三端智能体颜色统一"_s);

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
	f.prose->setProperty("text", u"- item one\n- ✅ 项目二"_s);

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

void TestProseText::bmpAndNonBmpEmojiSelectionAndCopy()
{
	ProseFixture f;
	QVERIFY(f.create(MarkdownProseQml));
	f.prose->setProperty("text", u"- ✅ BMP\n- ✅\uFE0F VS16\n- 🚀 non-BMP 🚀 end"_s);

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
	f.prose->setProperty("text", u"1. alpha\n2. beta\n\npara one\n\npara two"_s);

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

	f.prose->setProperty("text", u"line1  \nline2"_s);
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

	const QString rawMarkdown = u"Inline $\\frac{a+b}{c}$ math"_s;
	f.prose->setProperty("rawMarkdown", rawMarkdown);
	f.prose->setProperty("text", refgui::session::markdownForDisplay(rawMarkdown));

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
	f.prose->setProperty("rawMarkdown", raw1);
	f.prose->setProperty("text", refgui::session::markdownForDisplay(raw1));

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
	f.prose->setProperty("rawMarkdown", raw2);
	f.prose->setProperty("text", refgui::session::markdownForDisplay(raw2));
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
		f.prose->setProperty("rawMarkdown", raw);
		f.prose->setProperty("text", refgui::session::markdownForDisplay(raw));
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
		f.prose->setProperty("rawMarkdown", rawWithSentinel);
		f.prose->setProperty("text", refgui::session::markdownForDisplay(rawWithSentinel));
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
	const QString rawMarkdown = u"想要**“$x^2$”**吗"_s;
	f.prose->setProperty("rawMarkdown", rawMarkdown);
	f.prose->setProperty("text", refgui::session::markdownForDisplay(rawMarkdown));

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

QTEST_MAIN(TestProseText)
#include "tst_prose_text.moc"
