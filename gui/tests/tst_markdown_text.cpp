#include "session/markdown_text.h"
#include "session/markdown_importer.h"
#include "session/stream_commit.h"
#include "session/preview_image.h"
#include "../third_party/md4c/md4c.h"

#include <QColor>
#include <QFont>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QGuiApplication>
#include <QRandomGenerator>
#include <QTextBlock>
#include <QTextCursor>
#include <QTextDocument>
#include <QTextFragment>
#include <QTextFrame>
#include <QTextList>
#include <QTextTable>
#include <QtTest>

#include <algorithm>
#include <functional>

using namespace Qt::StringLiterals;
using refgui::session::appendMarkdown;
using refgui::session::CjkEmphasisSentinel;
using refgui::session::findSafeCommitOffset;
using refgui::session::imageIndex;
using refgui::session::ImageReferences;
using refgui::session::previewId;
using refgui::session::ImportContext;
using refgui::session::importContextFor;
using refgui::session::importMarkdown;
using refgui::session::ImportResult;
using refgui::session::MarkdownStyle;
using refgui::session::TaskMarkProperty;
using refgui::session::MathPlaceholderClose;
using refgui::session::MathPlaceholderOpen;
using refgui::session::PreparedMarkdown;
using refgui::session::prepareMarkdown;
class TestMarkdownText : public QObject
{
	Q_OBJECT

private slots:
	void turnsImagesIntoLinks();
	void escapesTagsAndComments();
	void leavesCodeSpansAlone();
	void leavesPlainTextAlone();
	void keepsEscapedCharacters();
	void leavesFencedBlocksAlone();
	void leavesUnclosedFencesAlone();
	void leavesIndentedBlocksAlone();
	void leavesFencesInListsAlone();
	void goesBackToTextAfterCode();
	void codeSpansDoNotCrossParagraphs();
	void leavesNoImageForTheRendererWhateverTheText();
	void convertsInlineMathToUnicode();
	void ignoresCurrencyAndCodeForInlineMath();
	void fallsBackGracefullyOnDeepOrLongInlineMath();
	void preparesInlineMathWithMarkersAndSkipsCode();
	void cjkFriendlyEmphasisBoldAndMultiSpan();
	void cjkFriendlyItalicBoldItalicAndStrikethrough();
	void cjkFriendlyIvsAmbiguousAndPseudoEmoji();
	void cjkFriendlyPreservesCommonMarkAndSpecialSyntax();
	void headingCodeSpanKeepsSizeAndWeight();
	void strongEmLinkCodeSpanInherit();
	void codeSpanInheritsDefaultBold();
	void imagesBecomeLinks();
	void recordsOnlyImageSpans();
	void boundsEmptyImageLabels();
	void matchesIndexedImageAlt();
	void reusesReferenceBindings();
	void parserReferenceModes();
	void previewIdBindsToSource();
	void rawHtmlIsText();
	void singleTildeStaysLiteral();
	void bareBreakTagBecomesLineBreak();
	void whitelistedInlineTagsFormat();
	void unmatchedAndForeignTagsStayLiteral();
	void inlineTagsKeepMathAnchors();
	void tableCellsUseInlineTags();
	void entitiesDecode();
	void nullCharBecomesReplacement();
	void tablesRender();
	void listsAndTasks();
	void embeddedCodeKeepsSource();
	void blockquoteColorAndLevel();
	void inlineMathAnchors();
	void cjkSentinelNeverInDocument();
	void sourceSentinelPreserved();
	void appendEqualsFullImport();
	void tailIsolatedFromPreviousBlock();
};

namespace
{

MarkdownStyle testStyle()
{
	return {
		u"JetBrains Mono"_s,
		QColor(u"#1f6feb"_s),
		QColor(u"#2b2f36"_s),
		QColor(u"#6e7681"_s),
		QColor(u"#fff1c2"_s),
	};
}

QTextCharFormat firstCharFormatFor(const QTextDocument& doc, const QString& needle)
{
	const qsizetype pos = doc.toPlainText().indexOf(needle);
	if(pos < 0)
	{
		return {};
	}
	for(QTextBlock block = doc.begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			const QTextFragment fragment = it.fragment();
			if(fragment.position() <= pos && pos < fragment.position() + fragment.length())
			{
				return fragment.charFormat();
			}
		}
	}
	return {};
}

int imagesInDocument(const QTextDocument& doc)
{
	int images = 0;
	for(QTextBlock block = doc.begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			images += it.fragment().charFormat().isImageFormat() ? 1 : 0;
		}
	}
	return images;
}

void renderMarkdownDocument(QTextDocument& doc, const QString& markdown)
{
	importMarkdown(&doc, markdown, testStyle(), importContextFor(markdown));
}

QString anchorHrefAt(const QTextDocument& doc, const QString& needle)
{
	const qsizetype pos = doc.toPlainText().indexOf(needle);
	if(pos < 0)
	{
		return {};
	}
	for(QTextBlock block = doc.begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			const QTextFragment fragment = it.fragment();
			if(fragment.position() <= pos && pos < fragment.position() + fragment.length())
			{
				return fragment.charFormat().anchorHref();
			}
		}
	}
	return {};
}

} // namespace

void TestMarkdownText::turnsImagesIntoLinks()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"![logo](http://example.com/a.png)"_s);
	QCOMPARE(doc.toPlainText(), u"logo"_s);
	QCOMPARE(anchorHrefAt(doc, u"logo"_s), u"http://example.com/a.png"_s);
	QCOMPARE(imagesInDocument(doc), 0);

	renderMarkdownDocument(doc, u"a ![x][ref] b"_s);
	QCOMPARE(doc.toPlainText(), u"a ![x][ref] b"_s);
	QCOMPARE(imagesInDocument(doc), 0);

	renderMarkdownDocument(doc, u"a ![x][ref] b\n\n[ref]: http://example.com/r.png"_s);
	QCOMPARE(doc.toPlainText(), u"a x b"_s);
	QCOMPARE(anchorHrefAt(doc, u"x"_s), u"http://example.com/r.png"_s);
	QCOMPARE(imagesInDocument(doc), 0);

	renderMarkdownDocument(doc, u"![](http://example.com/a.png \"t\")"_s);
	QCOMPARE(doc.toPlainText(), u"http://example.com/a.png"_s);
	QCOMPARE(anchorHrefAt(doc, u"http://example.com/a.png"_s), u"http://example.com/a.png"_s);
	QCOMPARE(imagesInDocument(doc), 0);
}

void TestMarkdownText::escapesTagsAndComments()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"<img src=\"http://example.com/x\">"_s);
	QCOMPARE(doc.toPlainText(), u"<img src=\"http://example.com/x\">"_s);
	QCOMPARE(imagesInDocument(doc), 0);

	renderMarkdownDocument(doc, u"</div><!-- c --><?x?>"_s);
	QCOMPARE(doc.toPlainText(), u"</div><!-- c --><?x?>"_s);
	QCOMPARE(imagesInDocument(doc), 0);
}

void TestMarkdownText::leavesCodeSpansAlone()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"use `<img>` and ``![x](y)`` here"_s);
	QCOMPARE(doc.toPlainText(), u"use <img> and ![x](y) here"_s);
	QVERIFY(firstCharFormatFor(doc, u"<img>"_s).fontFixedPitch());
	QVERIFY(firstCharFormatFor(doc, u"![x](y)"_s).fontFixedPitch());
	QCOMPARE(imagesInDocument(doc), 0);

	renderMarkdownDocument(doc, u"`<b>"_s);
	QCOMPARE(doc.toPlainText(), u"`<b>"_s);
	QCOMPARE(imagesInDocument(doc), 0);

	renderMarkdownDocument(doc, u"`<b>\n\n`"_s);
	QCOMPARE(doc.toPlainText(), u"`<b>\n`"_s);
	QCOMPARE(imagesInDocument(doc), 0);
}

void TestMarkdownText::leavesPlainTextAlone()
{
	QTextDocument doc;
	const QString text = u"Wow! 1 < 2 and a<b is not a tag, 3 <= 4.\n\n- item\n- [link](http://example.com)"_s;
	renderMarkdownDocument(doc, text);
	QCOMPARE(doc.toPlainText(), u"Wow! 1 < 2 and a<b is not a tag, 3 <= 4.\nitem\nlink"_s);
	QCOMPARE(anchorHrefAt(doc, u"link"_s), u"http://example.com"_s);
	QVERIFY(doc.findBlockByNumber(1).textList() != nullptr);
	QVERIFY(doc.findBlockByNumber(2).textList() != nullptr);
}

void TestMarkdownText::keepsEscapedCharacters()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"\\<b> \\![x](y)"_s);
	QCOMPARE(doc.toPlainText(), u"<b> !x"_s);
	QCOMPARE(anchorHrefAt(doc, u"x"_s), u"y"_s);
	QCOMPARE(imagesInDocument(doc), 0);

	renderMarkdownDocument(doc, u"trailing \\"_s);
	QCOMPARE(doc.toPlainText(), u"trailing \\"_s);
}

void TestMarkdownText::leavesFencedBlocksAlone()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"```cpp\nstd::vector<int> x; ![a](b)\n```\n"_s);
	QCOMPARE(doc.toPlainText(), u"std::vector<int> x; ![a](b)"_s);
	QVERIFY(firstCharFormatFor(doc, u"std::vector"_s).fontFixedPitch());
	QCOMPARE(imagesInDocument(doc), 0);

	renderMarkdownDocument(doc, u"~~~\n<b>x</b>\n~~~\n"_s);
	QCOMPARE(doc.toPlainText(), u"<b>x</b>"_s);
	QVERIFY(firstCharFormatFor(doc, u"<b>x</b>"_s).fontFixedPitch());

	renderMarkdownDocument(doc, u"````\n```\n<b>\n````\n"_s);
	QCOMPARE(doc.toPlainText(), u"```\n<b>"_s);
	QVERIFY(firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());

	renderMarkdownDocument(doc, u"```\n~~~\n<b>\n```\n"_s);
	QCOMPARE(doc.toPlainText(), u"~~~\n<b>"_s);
	QVERIFY(firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());
}

void TestMarkdownText::leavesUnclosedFencesAlone()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"```cpp\nstd::vector<int> x"_s);
	QCOMPARE(doc.toPlainText(), u"std::vector<int> x"_s);
	QVERIFY(firstCharFormatFor(doc, u"std::vector"_s).fontFixedPitch());

	renderMarkdownDocument(doc, u"text <b>\n\n~~~\n<i>"_s);
	QCOMPARE(doc.toPlainText(), u"text <b>\n<i>"_s);
	QVERIFY(!firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());
	QVERIFY(firstCharFormatFor(doc, u"<i>"_s).fontFixedPitch());

	renderMarkdownDocument(doc, u"```a``` <b>"_s);
	QCOMPARE(doc.toPlainText(), u"a <b>"_s);
	QVERIFY(firstCharFormatFor(doc, u"a"_s).fontFixedPitch());
	QVERIFY(!firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());
}

void TestMarkdownText::leavesIndentedBlocksAlone()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"Example:\n\n    indented <int>\n    more <b>\n"_s);
	QCOMPARE(doc.toPlainText(), u"Example:\nindented <int>\nmore <b>"_s);
	QVERIFY(!firstCharFormatFor(doc, u"Example:"_s).fontFixedPitch());
	QVERIFY(firstCharFormatFor(doc, u"indented"_s).fontFixedPitch());
	QVERIFY(firstCharFormatFor(doc, u"more <b>"_s).fontFixedPitch());

	renderMarkdownDocument(doc, u"\tx <int>"_s);
	QCOMPARE(doc.toPlainText(), u"x <int>"_s);
	QVERIFY(firstCharFormatFor(doc, u"x <int>"_s).fontFixedPitch());

	// Four spaces under a paragraph continue it.
	renderMarkdownDocument(doc, u"para\n    <b>"_s);
	QCOMPARE(doc.toPlainText(), u"para <b>"_s);
	QVERIFY(!firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());

	// A blank line inside the block does not end it.
	renderMarkdownDocument(doc, u"\n    <a>\n\n    <b>\n"_s);
	QCOMPARE(doc.toPlainText(), u"<a>\n\n<b>"_s);
	QVERIFY(firstCharFormatFor(doc, u"<a>"_s).fontFixedPitch());
	QVERIFY(firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());
}

void TestMarkdownText::leavesFencesInListsAlone()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"- item\n\n  ```\n  <b>\n  ```\n- next <b>"_s);
	QCOMPARE(doc.toPlainText(), u"item\n<b>\nnext <b>"_s);
	QVERIFY(firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());
	QVERIFY(doc.findBlockByNumber(2).textList() != nullptr);

	renderMarkdownDocument(doc, u"1. item\n\n       ```\n       <b>"_s);
	QCOMPARE(doc.toPlainText(), u"item\n```\n<b>"_s);
	QVERIFY(firstCharFormatFor(doc, u"```"_s).fontFixedPitch());

	// Four spaces inside a list item that are only its content are not code.
	renderMarkdownDocument(doc, u"- item\n\n    <b>"_s);
	QCOMPARE(doc.toPlainText(), u"item\n<b>"_s);
	QVERIFY(!firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());
}

void TestMarkdownText::goesBackToTextAfterCode()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"```\n<a>\n```\n<b> and `<c>`\n\n    <d>\n\n<e>"_s);
	QCOMPARE(doc.toPlainText(), u"<a>\n<b> and <c>\n<d>\n<e>"_s);
	QVERIFY(firstCharFormatFor(doc, u"<a>"_s).fontFixedPitch());
	QVERIFY(!firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());
	QVERIFY(firstCharFormatFor(doc, u"<c>"_s).fontFixedPitch());
	QVERIFY(firstCharFormatFor(doc, u"<d>"_s).fontFixedPitch());
	QVERIFY(!firstCharFormatFor(doc, u"<e>"_s).fontFixedPitch());
}

// A code span ends in its own paragraph. Backticks that look like its end further down are not its end,
// so the image between them is no code.
void TestMarkdownText::codeSpansDoNotCrossParagraphs()
{
	const QStringList texts{
		u"``![x](http://example.com/a.png)\n\n``"_s,
		u"`![x](http://example.com/a.png)\n\n`"_s,
		u"- `![x](http://example.com/a.png)\n- `"_s,
		u"> `![x](http://example.com/a.png)\n\n> `"_s,
		u"`![x](http://example.com/a.png)\n# heading `"_s,
	};
	for(const QString& text : texts)
	{
		QTextDocument doc;
		renderMarkdownDocument(doc, text);
		QCOMPARE(imagesInDocument(doc), 0);
	}
	QTextDocument doc;
	renderMarkdownDocument(doc, u"`![x](y)` and ``<b>``"_s);
	QCOMPARE(doc.toPlainText(), u"![x](y) and <b>"_s);
	QVERIFY(firstCharFormatFor(doc, u"![x](y)"_s).fontFixedPitch());
	QVERIFY(firstCharFormatFor(doc, u"<b>"_s).fontFixedPitch());
	QCOMPARE(imagesInDocument(doc), 0);
}

// Compares what the renderer makes of random mixes of the Markdown pieces that matter: whatever the
// order, no picture comes out of text that went through importMarkdown.
void TestMarkdownText::leavesNoImageForTheRendererWhateverTheText()
{
	const QStringList pieces{u"`"_s, u"``"_s, u"```"_s, u"~~~"_s, u"![x](http://example.com/a.png)"_s, u"![x][r]"_s, u"\n"_s, u"\n\n"_s, u"- "_s,
	                         u"1. "_s, u"> "_s, u"    "_s, u"\t"_s, u"# "_s, u"<b>"_s, u"<img src=u>"_s, u"x"_s, u" "_s, u"\\"_s, u"["_s, u"]"_s, u"(u)"_s, u"*"_s, u"!"_s};
	constexpr quint32 Seed = 20240131;
	constexpr int Iterations = 4000;
	constexpr int MaxPieces = 14;
	const MarkdownStyle style = testStyle();
	QRandomGenerator random(Seed);
	for(int i = 0; i < Iterations; ++i)
	{
		QString text;
		const int count = 1 + random.bounded(MaxPieces);
		for(int piece = 0; piece < count; ++piece)
		{
			text += pieces.at(random.bounded(static_cast<int>(pieces.size())));
		}
		QTextDocument doc;
		importMarkdown(&doc, text, style, importContextFor(text));
		QVERIFY2(imagesInDocument(doc) == 0, qPrintable(u"%1: %2"_s.arg(i).arg(QString(text).replace(u'\n', u"\\n"_s))));
	}
}

void TestMarkdownText::convertsInlineMathToUnicode()
{
	QTextDocument doc;
	renderMarkdownDocument(doc, u"$\\alpha + \\beta \\leq \\gamma$"_s);
	QCOMPARE(doc.toPlainText(), u"α + β ≤ γ"_s);
	renderMarkdownDocument(doc, u"\\(E = mc^2\\)"_s);
	QCOMPARE(doc.toPlainText(), u"E = mc²"_s);
	renderMarkdownDocument(doc, u"$\\sum_{i=1}^{n} x_i$"_s);
	QCOMPARE(doc.toPlainText(), u"∑ᵢ₌₁ⁿ xᵢ"_s);
	renderMarkdownDocument(doc, u"$\\frac{a+b}{c}$"_s);
	QCOMPARE(doc.toPlainText(), u"(a+b)/c"_s);
	renderMarkdownDocument(doc, u"$\\sqrt{x^2 + 1}$"_s);
	QCOMPARE(doc.toPlainText(), u"√(x² + 1)"_s);
	renderMarkdownDocument(doc, u"$x \\in \\mathbb{R}^n$"_s);
	QCOMPARE(doc.toPlainText(), u"x ∈ ℝⁿ"_s);
	renderMarkdownDocument(doc, u"当$x > 0$时"_s);
	QCOMPARE(doc.toPlainText(), u"当x > 0时"_s);
	renderMarkdownDocument(doc, u"$a<b$ and $x_{max}$"_s);
	QCOMPARE(doc.toPlainText(), u"a<b and xₘₐₓ"_s);
	renderMarkdownDocument(doc, u"$x_{yz}$"_s);
	QCOMPARE(doc.toPlainText(), u"x_(yz)"_s);
}

void TestMarkdownText::ignoresCurrencyAndCodeForInlineMath()
{
	const MarkdownStyle style = testStyle();
	QTextDocument doc;
	QCOMPARE(importMarkdown(&doc, u"$5 and $10"_s, style, ImportContext{}).inlineMath.size(), 0);
	QCOMPARE(doc.toPlainText(), u"$5 and $10"_s);
	QCOMPARE(importMarkdown(&doc, u"costs $5-$10."_s, style, ImportContext{}).inlineMath.size(), 0);
	QCOMPARE(doc.toPlainText(), u"costs $5-$10."_s);
	QCOMPARE(importMarkdown(&doc, u"\\$x^2\\$"_s, style, ImportContext{}).inlineMath.size(), 0);
	QCOMPARE(doc.toPlainText(), u"$x^2$"_s);
	QCOMPARE(importMarkdown(&doc, u"`$x^2$` and `\\(\\alpha\\)`"_s, style, ImportContext{}).inlineMath.size(), 0);
	QCOMPARE(doc.toPlainText(), u"$x^2$ and \\(\\alpha\\)"_s);
	QCOMPARE(importMarkdown(&doc, u"```latex\n$\\alpha + \\beta$\n```\n"_s, style, ImportContext{}).inlineMath.size(), 0);
	QCOMPARE(doc.toPlainText(), u"$\\alpha + \\beta$"_s);
	QCOMPARE(importMarkdown(&doc, u"Example:\n\n    $\\alpha + \\beta$\n"_s, style, ImportContext{}).inlineMath.size(), 0);
	QCOMPARE(doc.toPlainText(), u"Example:\n$\\alpha + \\beta$"_s);
}

void TestMarkdownText::fallsBackGracefullyOnDeepOrLongInlineMath()
{
	QTextDocument doc;
	const QString deepBraces = QString(128, u'{') + u"x"_s + QString(128, u'}');
	renderMarkdownDocument(doc, u'$' + deepBraces + u'$');
	QCOMPARE(doc.toPlainText(), deepBraces);

	const QString deepFrac = u"\\frac{1}{"_s.repeated(80) + u"2"_s + QString(80, u'}');
	renderMarkdownDocument(doc, u'$' + deepFrac + u'$');
	QCOMPARE(doc.toPlainText(), deepFrac);

	const QString overlong = u"\\alpha+"_s.repeated(800) + u"\\beta"_s;
	renderMarkdownDocument(doc, u'$' + overlong + u'$');
	QCOMPARE(doc.toPlainText(), overlong);
}

void TestMarkdownText::preparesInlineMathWithMarkersAndSkipsCode()
{
	QVERIFY(prepareMarkdown(u"plain text $5 and $10"_s, true, true).inlineMath.isEmpty());
	QVERIFY(prepareMarkdown(u"`$x^2$` and `\\(\\alpha\\)`"_s, true, true).inlineMath.isEmpty());
	QVERIFY(prepareMarkdown(u"`$x^2$`\n\n```\n\\(\\alpha\\)\n```\n"_s, true, true).inlineMath.isEmpty());

	const QString md = u"Let $x^2$ and \\(\\alpha + \\beta\\) and $$a_1$$ with `$ignored$` and $5."_s;
	const PreparedMarkdown prep = prepareMarkdown(md, true, true);
	QCOMPARE(prep.inlineMath.size(), 3);
	QCOMPARE(prep.inlineMath.at(0).tex, u"x^2"_s);
	QCOMPARE(prep.inlineMath.at(1).tex, u"\\alpha + \\beta"_s);
	QCOMPARE(prep.inlineMath.at(2).tex, u"a_1"_s);
	QVERIFY(prep.text.contains(MathPlaceholderOpen));
	QVERIFY(prep.text.contains(MathPlaceholderClose));
	QVERIFY(prep.text.contains(u"`$ignored$`"_s));
	QVERIFY(prep.text.contains(u"$5."_s));

	QTextDocument realDoc;
	renderMarkdownDocument(realDoc, md);
	QVERIFY(!realDoc.toPlainText().contains(MathPlaceholderOpen));
}

namespace
{

bool hasFormatOver(
	const QTextDocument& doc,
	const QString& needle,
	const std::function<bool(const QTextCharFormat&)>& predicate,
	qsizetype from = 0)
{
	const QString plain = doc.toPlainText();
	const qsizetype start = plain.indexOf(needle, from);
	if(start < 0 || needle.isEmpty())
	{
		return false;
	}
	const qsizetype end = start + needle.size();
	qsizetype checked = 0;
	for(QTextBlock block = doc.begin(); block.isValid(); block = block.next())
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
				if(!predicate(fragment.charFormat()))
				{
					return false;
				}
				checked += overlapEnd - overlapStart;
			}
		}
	}
	return checked == needle.size();
}

bool isBoldAt(const QTextDocument& doc, const QString& needle, qsizetype from = 0)
{
	return hasFormatOver(doc, needle, [](const QTextCharFormat& fmt) { return fmt.fontWeight() >= QFont::Bold; }, from);
}

bool isItalicAt(const QTextDocument& doc, const QString& needle, qsizetype from = 0)
{
	return hasFormatOver(doc, needle, [](const QTextCharFormat& fmt) { return fmt.fontItalic(); }, from);
}

bool isStrikeAt(const QTextDocument& doc, const QString& needle, qsizetype from = 0)
{
	return hasFormatOver(doc, needle, [](const QTextCharFormat& fmt) { return fmt.fontStrikeOut(); }, from);
}

bool isPlainAt(const QTextDocument& doc, const QString& needle, qsizetype from = 0)
{
	return hasFormatOver(
		doc,
		needle,
		[](const QTextCharFormat& fmt) {
			return fmt.fontWeight() < QFont::Bold && !fmt.fontItalic() && !fmt.fontStrikeOut();
		},
		from);
}

bool hasFormatAnywhere(const QTextDocument& doc, const std::function<bool(const QTextCharFormat&)>& predicate)
{
	for(QTextBlock block = doc.begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			if(predicate(it.fragment().charFormat()))
			{
				return true;
			}
		}
	}
	return false;
}

qsizetype lineBreaksIn(const QTextDocument& doc)
{
	return doc.toRawText().count(QChar(QChar::LineSeparator));
}

} // namespace

void TestMarkdownText::cjkFriendlyEmphasisBoldAndMultiSpan()
{
	QTextDocument doc;
	{
		const QString raw = u"想要**“除浏览器外一切照常自动打开”**且不想被更新覆盖"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), u"想要“除浏览器外一切照常自动打开”且不想被更新覆盖"_s);
		QVERIFY(!doc.toPlainText().contains(CjkEmphasisSentinel));
		QVERIFY(isPlainAt(doc, u"想要"_s));
		QVERIFY(isBoldAt(doc, u"“除浏览器外一切照常自动打开”"_s));
		QVERIFY(isPlainAt(doc, u"且不想被更新覆盖"_s));
	}
	{
		const QString raw = u"想要**“一”**和**“二”**吗"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), u"想要“一”和“二”吗"_s);
		QVERIFY(isPlainAt(doc, u"想要"_s));
		QVERIFY(isBoldAt(doc, u"“一”"_s));
		QVERIFY(isPlainAt(doc, u"和"_s));
		QVERIFY(isBoldAt(doc, u"“二”"_s));
		QVERIFY(isPlainAt(doc, u"吗"_s));
	}
	{
		const QString raw = u"**一，**二**三**"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), u"一，二三"_s);
		QVERIFY(isBoldAt(doc, u"一，"_s));
		QVERIFY(isPlainAt(doc, u"二"_s));
		QVERIFY(isBoldAt(doc, u"三"_s));
	}
	{
		renderMarkdownDocument(doc, u"**注意，**这里要改"_s);
		QCOMPARE(doc.toPlainText(), u"注意，这里要改"_s);
		QVERIFY(isBoldAt(doc, u"注意，"_s));
		QVERIFY(isPlainAt(doc, u"这里要改"_s));
	}
	{
		renderMarkdownDocument(doc, u"**这句话。**这句话"_s);
		QCOMPARE(doc.toPlainText(), u"这句话。这句话"_s);
		QVERIFY(isBoldAt(doc, u"这句话。"_s));
		QVERIFY(isPlainAt(doc, u"这句话"_s, 4));
	}
	{
		renderMarkdownDocument(doc, u"**(이 문장)**이 문장"_s);
		QCOMPARE(doc.toPlainText(), u"(이 문장)이 문장"_s);
		QVERIFY(isBoldAt(doc, u"(이 문장)"_s));
		QVERIFY(isPlainAt(doc, u"이 문장"_s, 6));
	}
	{
		renderMarkdownDocument(doc, u"**この文。**この文"_s);
		QCOMPARE(doc.toPlainText(), u"この文。この文"_s);
		QVERIFY(isBoldAt(doc, u"この文。"_s));
		QVERIFY(isPlainAt(doc, u"この文"_s, 4));
	}
	{
		renderMarkdownDocument(doc, u"a**「b」**c"_s);
		QCOMPARE(doc.toPlainText(), u"a「b」c"_s);
		QVERIFY(isPlainAt(doc, u"a"_s));
		QVERIFY(isBoldAt(doc, u"「b」"_s));
		QVERIFY(isPlainAt(doc, u"c"_s));
	}
}

void TestMarkdownText::cjkFriendlyItalicBoldItalicAndStrikethrough()
{
	QTextDocument doc;
	{
		renderMarkdownDocument(doc, u"想要*“一”*和*“二”*吗"_s);
		QCOMPARE(doc.toPlainText(), u"想要“一”和“二”吗"_s);
		QVERIFY(isPlainAt(doc, u"想要"_s));
		QVERIFY(isItalicAt(doc, u"“一”"_s));
		QVERIFY(isPlainAt(doc, u"和"_s));
		QVERIFY(isItalicAt(doc, u"“二”"_s));
		QVERIFY(isPlainAt(doc, u"吗"_s));
	}
	{
		renderMarkdownDocument(doc, u"想要***“一”***吗"_s);
		QCOMPARE(doc.toPlainText(), u"想要“一”吗"_s);
		QVERIFY(isBoldAt(doc, u"“一”"_s));
		QVERIFY(isItalicAt(doc, u"“一”"_s));
		QVERIFY(isPlainAt(doc, u"想要"_s));
		QVERIFY(isPlainAt(doc, u"吗"_s));
	}
	{
		renderMarkdownDocument(doc, u"想要~~“一”~~和~~“二”~~吗"_s);
		QCOMPARE(doc.toPlainText(), u"想要“一”和“二”吗"_s);
		QVERIFY(isStrikeAt(doc, u"“一”"_s));
		QVERIFY(isPlainAt(doc, u"和"_s));
		QVERIFY(isStrikeAt(doc, u"“二”"_s));
	}
	{
		const QString approx1 = u"大约10~20个"_s;
		QCOMPARE(prepareMarkdown(approx1, true, true).text, approx1);
		renderMarkdownDocument(doc, approx1);
		QCOMPARE(doc.toPlainText(), approx1);
		QVERIFY(isPlainAt(doc, approx1));

		const QString approx2 = u"（约~5分钟）"_s;
		QCOMPARE(prepareMarkdown(approx2, true, true).text, approx2);
		renderMarkdownDocument(doc, approx2);
		QCOMPARE(doc.toPlainText(), approx2);
		QVERIFY(isPlainAt(doc, approx2));
	}
}

void TestMarkdownText::cjkFriendlyIvsAmbiguousAndPseudoEmoji()
{
	QTextDocument doc;
	{
		const QString raw = u"**葛\U000E0101**(b)c"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), u"葛\U000E0101(b)c"_s);
		QVERIFY(isBoldAt(doc, u"葛\U000E0101"_s));
		QVERIFY(isPlainAt(doc, u"(b)c"_s));
	}
	{
		const QString raw = u"**a”\uFE01**(b)"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), u"a”\uFE01(b)"_s);
		QVERIFY(isBoldAt(doc, u"a”\uFE01"_s));
		QVERIFY(isPlainAt(doc, u"(b)"_s));
	}
	{
		const QString raw = u"“\uFE01**(a)**"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), u"“\uFE01(a)"_s);
		QVERIFY(isPlainAt(doc, u"“\uFE01"_s));
		QVERIFY(isBoldAt(doc, u"(a)"_s));
	}
	{
		const QString raw = u"a**“\uFE01b”**c"_s;
		QCOMPARE(prepareMarkdown(raw, true, true).text, raw);
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		const QString raw = u"“\uFE00**(a)**"_s;
		QCOMPARE(prepareMarkdown(raw, true, true).text, raw);
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		const QString raw = u"x \uFE01**(a)**"_s;
		QCOMPARE(prepareMarkdown(raw, true, true).text, raw);
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		renderMarkdownDocument(doc, u"**〰**中文"_s);
		QCOMPARE(doc.toPlainText(), u"〰中文"_s);
		QVERIFY(isBoldAt(doc, u"〰"_s));
		QVERIFY(isPlainAt(doc, u"中文"_s));
	}
	{
		renderMarkdownDocument(doc, u"**中文**〰"_s);
		QCOMPARE(doc.toPlainText(), u"中文〰"_s);
		QVERIFY(isBoldAt(doc, u"中文"_s));
		QVERIFY(isPlainAt(doc, u"〰"_s));
	}
	{
		renderMarkdownDocument(doc, u"**㊗**中文"_s);
		QCOMPARE(doc.toPlainText(), u"㊗中文"_s);
		QVERIFY(isBoldAt(doc, u"㊗"_s));
		QVERIFY(isPlainAt(doc, u"中文"_s));
	}
	{
		renderMarkdownDocument(doc, u"**中文**㊙"_s);
		QCOMPARE(doc.toPlainText(), u"中文㊙"_s);
		QVERIFY(isBoldAt(doc, u"中文"_s));
		QVERIFY(isPlainAt(doc, u"㊙"_s));
	}
	{
		renderMarkdownDocument(doc, u"a**㊗**b"_s);
		QCOMPARE(doc.toPlainText(), u"a㊗b"_s);
		QVERIFY(isPlainAt(doc, u"a"_s));
		QVERIFY(isBoldAt(doc, u"㊗"_s));
		QVERIFY(isPlainAt(doc, u"b"_s));
	}
}

void TestMarkdownText::cjkFriendlyPreservesCommonMarkAndSpecialSyntax()
{
	QTextDocument doc;
	{
		renderMarkdownDocument(doc, u"a**\"b\"**c"_s);
		QCOMPARE(doc.toPlainText(), u"a**\"b\"**c"_s);
		QVERIFY(isPlainAt(doc, u"a**\"b\"**c"_s));
	}
	{
		renderMarkdownDocument(doc, u"foo_bar_baz"_s);
		QCOMPARE(doc.toPlainText(), u"foo_bar_baz"_s);
		QVERIFY(isPlainAt(doc, u"foo_bar_baz"_s));
	}
	{
		const QString emojiRaw = u"a**🚀**b"_s;
		QCOMPARE(prepareMarkdown(emojiRaw, true, true).text, emojiRaw);
		renderMarkdownDocument(doc, emojiRaw);
		QCOMPARE(doc.toPlainText(), emojiRaw);
		QVERIFY(isPlainAt(doc, emojiRaw));
	}
	{
		renderMarkdownDocument(doc, u"*a**「b」*"_s);
		QCOMPARE(doc.toPlainText(), u"a**「b」"_s);
		QVERIFY(hasFormatOver(doc, u"a**「b」"_s, [](const QTextCharFormat& fmt) {
			return fmt.fontItalic() && fmt.fontWeight() < QFont::Bold;
		}));
	}
	{
		const QString codeSpan = u"`想要**“一”**吗`"_s;
		QCOMPARE(prepareMarkdown(codeSpan, true, true).text, codeSpan);
		const QString fenced = u"```\n想要**“一”**吗\n```\n"_s;
		QCOMPARE(prepareMarkdown(fenced, true, true).text, fenced);
		const QString indented = u"    想要**“一”**吗\n"_s;
		QCOMPARE(prepareMarkdown(indented, true, true).text, indented);
		const QString escapedDouble = u"想要\\*\\*“一”\\*\\*吗"_s;
		QVERIFY(!prepareMarkdown(escapedDouble, true, true).text.contains(CjkEmphasisSentinel));
		const QString escapedSingle = u"想要\\*“一”\\*吗"_s;
		QVERIFY(!prepareMarkdown(escapedSingle, true, true).text.contains(CjkEmphasisSentinel));
	}
	{
		const QString linkMd = u"[想要**“链接”**吗](https://example.com/a**“b”**c)"_s;
		const QString prepared = prepareMarkdown(linkMd, true, true).text;
		QVERIFY(!prepared.mid(prepared.indexOf(u"]("_s)).contains(CjkEmphasisSentinel));
		renderMarkdownDocument(doc, linkMd);
		QCOMPARE(doc.toPlainText(), u"想要“链接”吗"_s);
		QVERIFY(isBoldAt(doc, u"“链接”"_s));
		QCOMPARE(anchorHrefAt(doc, u"“链接”"_s), u"https://example.com/a**“b”**c"_s);
	}
	{
		const QString bareUrl = u"https://example.com/a**“b”**c"_s;
		QVERIFY(!prepareMarkdown(bareUrl, true, true).text.contains(CjkEmphasisSentinel));
		const QString linkRef = u"[ref]: https://example.com/a**“b”**c"_s;
		QVERIFY(!prepareMarkdown(linkRef, true, true).text.contains(CjkEmphasisSentinel));
		const QString boldQuotedUrl = u"**“https://a.com”**后"_s;
		renderMarkdownDocument(doc, boldQuotedUrl);
		QCOMPARE(doc.toPlainText(), u"“https://a.com”后"_s);
		QVERIFY(isBoldAt(doc, u"“https://a.com”"_s));
		QVERIFY(isPlainAt(doc, u"后"_s));
	}
	{
		const QString withSentinel = u"想要**“一”**\u2CF9吗"_s;
		QVERIFY(!importContextFor(withSentinel).cjkEmphasis);
		renderMarkdownDocument(doc, withSentinel);
		QVERIFY(doc.toPlainText().contains(CjkEmphasisSentinel));
	}
}

namespace
{
QString documentSignature(const QTextDocument& doc)
{
	QStringList lines;
	int tableCount = 0;
	for(QTextFrame* frame : doc.rootFrame()->childFrames())
	{
		if(const auto* table = qobject_cast<QTextTable*>(frame))
		{
			++tableCount;
			lines += u"TABLE(%1x%2)"_s.arg(table->rows()).arg(table->columns());
		}
	}
	lines += u"TABLES=%1"_s.arg(tableCount);

	for(QTextBlock block = doc.begin(); block.isValid(); block = block.next())
	{
		const QTextBlockFormat bf = block.blockFormat();
		const QTextList* list = block.textList();
		const int listStyle = list ? static_cast<int>(list->format().style()) : 0;
		const int listIndent = list ? list->format().indent() : 0;
		const int listStart = list ? list->format().start() : 0;
		lines += u"B%1|text=%2|h=%3|indent=%4|list=%5:%6:%7|marker=%8|bq=%9"_s
		             .arg(block.blockNumber())
		             .arg(block.text())
		             .arg(bf.headingLevel())
		             .arg(bf.indent())
		             .arg(listStyle)
		             .arg(listIndent)
		             .arg(listStart)
		             .arg(static_cast<int>(bf.marker()))
		             .arg(bf.intProperty(QTextFormat::BlockQuoteLevel));
		lines += u"task=%1"_s.arg(bf.intProperty(TaskMarkProperty));
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			const QTextFragment frag = it.fragment();
			const QTextCharFormat cf = frag.charFormat();
			lines += u"  F|t=%1|w=%2|i=%3|s=%4|href=%5|fp=%6|fsa=%7"_s
			             .arg(frag.text())
			             .arg(cf.fontWeight())
			             .arg(cf.fontItalic() ? 1 : 0)
			             .arg(cf.fontStrikeOut() ? 1 : 0)
			             .arg(cf.anchorHref())
			             .arg(cf.fontFixedPitch() ? 1 : 0)
			             .arg(cf.intProperty(QTextFormat::FontSizeAdjustment));
		}
	}
	return lines.join(u'\n');
}

} // namespace

void TestMarkdownText::headingCodeSpanKeepsSizeAndWeight()
{
	const MarkdownStyle style = testStyle();
	for(int level = 1; level <= 6; ++level)
	{
		QTextDocument doc;
		const QString md = QString(level, u'#') + u" a `b`"_s;
		importMarkdown(&doc, md, style, ImportContext{});
		const QTextCharFormat fmt = firstCharFormatFor(doc, u"b"_s);
		QCOMPARE(fmt.fontWeight(), QFont::Bold);
		QCOMPARE(fmt.intProperty(QTextFormat::FontSizeAdjustment), 4 - level);
		QVERIFY(fmt.fontFixedPitch());
		QCOMPARE(fmt.fontFamilies().toStringList(), QStringList{style.monoFamily});
		QVERIFY(fmt.background().style() != Qt::NoBrush);
		QCOMPARE(fmt.background().color(), style.codeBackground);
	}
}

void TestMarkdownText::strongEmLinkCodeSpanInherit()
{
	const MarkdownStyle style = testStyle();
	{
		QTextDocument doc;
		importMarkdown(&doc, u"**`b`**"_s, style, ImportContext{});
		const QTextCharFormat fmt = firstCharFormatFor(doc, u"b"_s);
		QVERIFY(fmt.fontWeight() >= QFont::Bold);
		QVERIFY(fmt.fontFixedPitch());
		QCOMPARE(fmt.fontFamilies().toStringList(), QStringList{style.monoFamily});
		QCOMPARE(fmt.background().color(), style.codeBackground);
	}
	{
		QTextDocument doc;
		importMarkdown(&doc, u"*`b`*"_s, style, ImportContext{});
		const QTextCharFormat fmt = firstCharFormatFor(doc, u"b"_s);
		QVERIFY(fmt.fontItalic());
		QVERIFY(fmt.fontFixedPitch());
	}
	{
		QTextDocument doc;
		importMarkdown(&doc, u"[`b`](https://example.com)"_s, style, ImportContext{});
		const QTextCharFormat fmt = firstCharFormatFor(doc, u"b"_s);
		QVERIFY(fmt.isAnchor());
		QCOMPARE(fmt.anchorHref(), u"https://example.com"_s);
		QVERIFY(fmt.fontUnderline());
		QCOMPARE(fmt.foreground().color(), style.linkColor);
		QVERIFY(fmt.fontFixedPitch());
	}
}

void TestMarkdownText::codeSpanInheritsDefaultBold()
{
	const MarkdownStyle style = testStyle();
	QTextDocument doc;
	QFont boldFont = doc.defaultFont();
	boldFont.setBold(true);
	doc.setDefaultFont(boldFont);
	importMarkdown(&doc, u"`b`"_s, style, ImportContext{});
	const QTextCharFormat fmt = firstCharFormatFor(doc, u"b"_s);
	QVERIFY(!fmt.hasProperty(QTextFormat::FontWeight));
	QVERIFY(fmt.font().bold());
}

void TestMarkdownText::recordsOnlyImageSpans()
{
	QFile fixtures(QStringLiteral(REF_FIXTURES_DIR "/markdown-images.json"));
	QVERIFY(fixtures.open(QIODevice::ReadOnly));
	const QJsonArray vectors = QJsonDocument::fromJson(fixtures.readAll()).array();
	QVERIFY(!vectors.isEmpty());
	QTextDocument doc;
	for(const QJsonValue& value : vectors)
	{
		const QJsonObject vector = value.toObject();
		const QString source = vector.value(u"markdown"_s).toString();
		const ImportResult result = importMarkdown(&doc, source, testStyle(), importContextFor(source));
		QJsonArray actual;
		for(const auto& image : result.inlineImages)
		{
			actual.append(image.src);
			QVERIFY(image.length > 0);
		}
		QCOMPARE(actual, vector.value(u"sources"_s).toArray());
	}
	const QString mixed = u"$x$ ![图](a&#xE000;&#xE010;&#xE001;) ![图](a\\(甲&amp;乙\\).png \"$title$\")"_s;
	const auto attrs = importMarkdown(&doc, mixed, testStyle(), importContextFor(mixed));
	QCOMPARE(attrs.inlineMath.size(), 1);
	QCOMPARE(attrs.inlineImages.size(), 2);
	QCOMPARE(attrs.inlineImages.first().src, u"a\uE000\uE010\uE001"_s);
	QCOMPARE(attrs.inlineImages.last().src, u"a(甲&乙).png"_s);
	QCOMPARE(attrs.inlineImages.last().title, u"$title$"_s);
	const QString cross = u"[![a](left\\(.png)](https://example.org/p\\(1\\)) ![b](right\\).png) ![c]($a$&#x2CF9;)"_s;
	const auto linked = importMarkdown(&doc, cross, testStyle(), importContextFor(cross));
	QCOMPARE(linked.inlineImages.size(), 3);
	QCOMPARE(linked.inlineImages.at(0).src, u"left(.png"_s);
	QCOMPARE(linked.inlineImages.at(0).outerHref, u"https://example.org/p(1)"_s);
	QCOMPARE(linked.inlineImages.at(1).src, u"right).png"_s);
	QCOMPARE(linked.inlineImages.last().src, u"$a$\u2CF9"_s);
	const QString shared = u"![a][$x$] ![$x$]\n\n[$x$]:\n  a\\(甲&amp;乙\\).png \""_s + QString(4096, u't') + u'"';
	const auto repeated = importMarkdown(&doc, shared, testStyle(), importContextFor(shared));
	QCOMPARE(repeated.inlineImages.size(), 2);
	QCOMPARE(repeated.inlineImages.first().src, u"a(甲&乙).png"_s);
	QCOMPARE(repeated.inlineImages.first().title.size(), 4096);
	QVERIFY(repeated.inlineImages.first().title.constData() == repeated.inlineImages.last().title.constData());
	const QString quotedPath = u"![x](./O'Brien\\(甲&amp;乙\\).png)"_s;
	const auto quoted = importMarkdown(&doc, quotedPath, testStyle(), importContextFor(quotedPath));
	QCOMPARE(quoted.inlineImages.size(), 1);
	QCOMPARE(quoted.inlineImages.first().src, u"./O'Brien(甲&乙).png"_s);
	const QString large(8192, u'x');
	const QString cellText = u"[![][i]][o]"_s;
	const ImageReferences references{cellText + u"\n\n[i]: "_s + large + u" \""_s + large + u"\"\n[o]: https://example.org/"_s + large + u'\n', u"version"_s};
	QCOMPARE(references.source(cellText), cellText);
	const auto renderCell = [&] {
		const QString source = references.source(cellText);
		auto context = importContextFor(source);
		context.previewAttributes = references.pool;
		return importMarkdown(&doc, source, testStyle(), context).inlineImages;
	};
	const auto one = renderCell();
	const auto two = renderCell();
	QCOMPARE(one.size(), 1);
	QCOMPARE(two.size(), 1);
	QCOMPARE(doc.toPlainText().size(), 1);
	QCOMPARE(doc.toPlainText(), u"\uFFFC"_s);
	QCOMPARE(one.first().outerHref, u"https://example.org/"_s + large);
	QCOMPARE(one.first().title, large);
	QVERIFY(one.first().src.constData() == two.first().src.constData());
	QVERIFY(one.first().title.constData() == two.first().title.constData());
	QVERIFY(one.first().outerHref.constData() == two.first().outerHref.constData());
	const auto indexed = refgui::session::imageIndex(cellText, references);
	QCOMPARE(indexed.size(), 1);
	QCOMPARE(indexed.first().src, one.first().src);
	const QString cell = u"![b][r] ![no][missing]"_s;
	const ImageReferences defs{cell + u"\n\n```\n[r]: code\n```\n\n[r]: first\n[r]: last"_s, u"defs"_s};
	const auto index = imageIndex(cell, defs);
	QCOMPARE(index.size(), 1);
	QCOMPARE(index.first().src, u"first"_s);
	const auto refs = importMarkdown(&doc, cell, testStyle(), {true, true, defs.pool});
	QCOMPARE(refs.inlineImages.size(), 1);
	QCOMPARE(refs.inlineImages.first().src, u"first"_s);
	const QString wrapped = u"[![**one** ![two](nested)](abc \"title\")](https://example.org) $x$"_s;
	const ImportResult result = importMarkdown(&doc, wrapped, testStyle(), importContextFor(wrapped));
	QCOMPARE(result.inlineImages.size(), 1);
	const auto& image = result.inlineImages.first();
	QCOMPARE(image.src, u"abc"_s);
	QCOMPARE(image.title, u"title"_s);
	QCOMPARE(image.alt, u"one two"_s);
	QCOMPARE(image.outerHref, u"https://example.org"_s);
	QCOMPARE(result.inlineMath.size(), 1);
}

void TestMarkdownText::boundsEmptyImageLabels()
{
	QTextDocument doc;
	for(int length : {127, 128, 129})
	{
		const QString src(length, u'x');
		const QString label = length <= 128 ? src : u"Image"_s;
		const QString alt(200, u'a');
		const QString input = u"L ![]("_s + src + u") !["_s + alt + u"](a) R"_s;
		const auto result = importMarkdown(&doc, input, testStyle(), importContextFor(input));
		QCOMPARE(doc.toPlainText(), u"L "_s + label + u' ' + alt + u" R"_s);
		QCOMPARE(result.inlineImages.size(), 2);
		QCOMPARE(result.inlineImages.first().length, label.size());
		QVERIFY(result.inlineImages.first().alt.isEmpty());
		QCOMPARE(result.inlineImages.last().alt, alt);
		QCOMPARE(anchorHrefAt(doc, label), src);
		QCOMPARE(imagesInDocument(doc), 0);
	}

	const QString prefix(256 * 1024, u'x');
	const QString src = prefix + u"(&)"_s;
	const QString input = u"L "_s + u"![][r] "_s.repeated(1000) + u"R\n\n[r]: "_s + prefix + u"\\(&amp;\\) \"t&amp;\""_s;
	const ImageReferences refs(input, u"long"_s);
	for(bool preview : {true, false, true})
	{
		auto context = importContextFor(input);
		if(preview)
		{
			context.previewAttributes = refs.pool;
		}
		const auto result = importMarkdown(&doc, input, testStyle(), context);
		const QString label = preview ? u"\uFFFC"_s : u"Image"_s;
		QCOMPARE(result.inlineImages.size(), 1000);
		QVERIFY(doc.characterCount() <= 4 + 1000 * 129);
		QCOMPARE(doc.toPlainText(), u"L "_s + (label + u' ').repeated(1000) + u'R');
		QCOMPARE(imagesInDocument(doc), 0);
		QCOMPARE(anchorHrefAt(doc, label), src);
		const auto& first = result.inlineImages.first();
		QCOMPARE(first.src, src);
		QCOMPARE(first.title, u"t&"_s);
		int position = 2;
		for(const auto& image : result.inlineImages)
		{
			QVERIFY(image.src.constData() == first.src.constData());
			QVERIFY(image.title.constData() == first.title.constData());
			QVERIFY(image.alt.isEmpty());
			QCOMPARE(image.start, position);
			QCOMPARE(image.length, label.size());
			position += image.length + 1;
		}
	}
	QCOMPARE(refs.stats().definitionBinds, 1ULL);
	QCOMPARE(refs.stats().definitionDigests, 1ULL);
}

void TestMarkdownText::matchesIndexedImageAlt()
{
	QTextDocument doc;
	const auto check = [&](const QString& input, const QStringList& expected, int mathCount) {
		const ImageReferences refs(input, u"alt"_s);
		const auto index = imageIndex(input, refs);
		const auto result = importMarkdown(&doc, input, testStyle(), {true, true, refs.pool});
		QCOMPARE(index.size(), expected.size());
		QCOMPARE(result.inlineImages.size(), expected.size());
		QTextCursor cursor(&doc);
		qsizetype replacements = 0;
		int end = 0;
		for(qsizetype i = 0; i < expected.size(); ++i)
		{
			const auto& image = result.inlineImages.at(i);
			QCOMPARE(index.at(i).src, image.src);
			QCOMPARE(index.at(i).alt, expected.at(i));
			QCOMPARE(image.alt, expected.at(i));
			QVERIFY(image.start >= end);
			end = image.start + image.length;
			cursor.setPosition(image.start);
			cursor.setPosition(end, QTextCursor::KeepAnchor);
			if(image.alt.isEmpty())
			{
				++replacements;
				QCOMPARE(image.length, 1);
				QCOMPARE(cursor.selectedText(), u"\uFFFC"_s);
			}
			else
			{
				QCOMPARE(cursor.selectedText(), image.alt);
			}
		}
		QCOMPARE(doc.toPlainText().count(u'\uFFFC'), replacements);
		QCOMPARE(result.inlineMath.size(), mathCount);
		for(const auto& math : result.inlineMath)
		{
			cursor.setPosition(math.start);
			cursor.setPosition(math.start + math.length, QTextCursor::KeepAnchor);
			QCOMPARE(cursor.selectedText(), math.tex == u"x^2" ? u"x²"_s : math.tex);
		}
	};
	check(u"![]() ![](<>) ![前![](b)后](a) ![![](b)](c) ![![内](b)]() ![有字]()"_s, {u"前后"_s, QString()}, 0);
	QVERIFY(doc.toPlainText().contains(u"内 有字"));
	QVERIFY(!firstCharFormatFor(doc, u"内"_s).isAnchor());
	QCOMPARE(anchorHrefAt(doc, u"前后"_s), u"a"_s);
	const auto plain = importMarkdown(&doc, u"![]() ![前![](b)后](a) ![![内](b)]()"_s, testStyle(), {});
	QCOMPARE(plain.inlineImages.size(), 1);
	QCOMPARE(doc.toPlainText(), u" 前后 内"_s);
	QVERIFY(!firstCharFormatFor(doc, u"内"_s).isAnchor());
	check(u"$p$ ![$x^2$](a) [![$x^2$ $y$](b)](outer) $q$"_s, {u"x²"_s, u"x² y"_s}, 5);
	check(u"![$x$]\n\n[$x$]: a"_s, {u"$x$"_s}, 0);
	check(u"<i>out</i> ![**中文** `x` &amp; <b>bold</b><br>ok <z>](a)"_s, {u"中文 x & bold\u2028ok <z>"_s}, 0);
	check(u"![soft\nbreak  \nhard](a) ![a\0b](b)"_s, {u"soft break\u2028hard"_s, u"a\uFFFDb"_s}, 0);
	check(u"![a&#xFDD0;b](pic) ![a&#xFDD1;b](pic)"_s, {u"a\u2029b"_s, u"a\u2029b"_s}, 0);
	check(u"![a\uFDD0b](pic) ![a\uFDD1b](pic)"_s, {u"a\u2029b"_s, u"a\u2029b"_s}, 0);
	const ImageReferences frames{u"[r]: a&#xFDD0;b \"c&#xFDD1;d\""_s, u"frames"_s};
	const auto bound = imageIndex(u"![a\uFDD1b][r]"_s, frames);
	QCOMPARE(bound.size(), 1);
	QCOMPARE(bound.first().alt, u"a\u2029b"_s);
	QCOMPARE(bound.first().src, u"a\uFDD0b"_s);
	QCOMPARE(bound.first().title, u"c\uFDD1d"_s);
	QCOMPARE(previewId(u"m"_s, 0, bound.first()), previewId(u"m"_s, 0, u"a\uFDD0b"_s));
	check(u"![\uE000\uE010\uE001 $x$ \u2CF9](a)"_s, {u"\uE000\uE010\uE001 $x$ \u2CF9"_s}, 0);
	check(u"$x$ ![&#xE000;&#xE010;&#xE001;&#x2CF9;](a)"_s, {u"\uE000\uE010\uE001\u2CF9"_s}, 1);
	const QString cell = u"![$x^2$](a)"_s;
	const ImageReferences other{u"\uE000\n\n[r]: a"_s, u"other"_s};
	const ImageReferences collision{u"[r]: a \"\uE000\""_s, u"collision"_s};
	const auto expanded = imageIndex(cell, other);
	const auto literal = imageIndex(cell, collision);
	QCOMPARE(expanded.size(), 1);
	QCOMPARE(literal.size(), 1);
	QCOMPARE(expanded.first().alt, u"x²"_s);
	QCOMPARE(literal.first().alt, u"$x^2$"_s);
	const auto original = imageIndex(u"![a\uFFFCb](src)"_s, {});
	QCOMPARE(original.size(), 1);
	QCOMPARE(original.first().alt, u"a\uFFFCb"_s);
}

void TestMarkdownText::reusesReferenceBindings()
{
	QTextDocument doc;
	for(int pass = 0; pass < 12; ++pass)
	{
		const QString suffix = QString::number(pass);
		const ImageReferences refs{u"```\n[r]: code\n```\n\n<div>\n[r]: html\n</div>\n\n"_s
			+ u"[r]: first \"one\ntwo\"\n[R]: duplicate\n[Ä\n  B]: folded\n\n> [q]: quote\n\n- [l]: list\n\n[wrap]: out"_s + suffix, suffix};
		const QString cell = u"[plain][r] [![<i>img</i>][R]][wrap] ![r][] ![r] ![U][ä   b] ![q] ![l] ![x][local] <https://example.org/>\n\n[r]: shadow\n[local]: here"_s;
		const auto index = imageIndex(cell, refs);
		const auto result = importMarkdown(&doc, cell, testStyle(), {true, true, refs.pool});
		const QStringList expected{u"first"_s, u"first"_s, u"first"_s, u"folded"_s, u"quote"_s, u"list"_s, u"here"_s};
		QCOMPARE(result.inlineImages.size(), expected.size());
		QCOMPARE(index.size(), expected.size());
		for(qsizetype i = 0; i < expected.size(); ++i)
		{
			QCOMPARE(result.inlineImages.at(i).src, expected.at(i));
			QCOMPARE(index.at(i).src, expected.at(i));
		}
		QCOMPARE(anchorHrefAt(doc, u"plain"_s), u"first"_s);
		QCOMPARE(anchorHrefAt(doc, u"example.org"_s), u"https://example.org/"_s);
		QCOMPARE(result.inlineImages.first().outerHref, u"out"_s + suffix);
		QCOMPARE(index.first().outerHref, result.inlineImages.first().outerHref);
		QCOMPARE(index.first().alt, u"img"_s);
		QCOMPARE(index.first().title, u"one\ntwo"_s);
		const auto again = imageIndex(u"![r] ![a][Ä B]"_s, refs);
		QCOMPARE(again.size(), 2);
		QVERIFY(again.first().title.constData() == index.first().title.constData());
		QCOMPARE(again.last().src, u"folded"_s);
		QCOMPARE(refs.stats().collections, 1ULL);
		QCOMPARE(refs.stats().definitionBinds, 7ULL); // Five shared, one local per consumer.
	}
}

void TestMarkdownText::parserReferenceModes()
{
	const QByteArray dest(4096, 'd');
	const QByteArray defs = "[r]: " + dest + " \"first\"\n[R]: ignored\n\n";
	const QByteArray cell = "![img][R] [txt][r] ![d](direct) <https://example.org/>";
	const QByteArray input = defs + cell;
	struct Trace
	{
		QByteArrayView dest;
		int expectedSlot = 0;
		int events = 0;
		int binds = 0;
		int definitions = 0;
		int doc = 0;
	};
	MD_PARSER parser{};
	parser.enter_block = parser.leave_block = [](MD_BLOCKTYPE type, void*, void* data) {
		if(type == MD_BLOCK_DOC)
		{
			++static_cast<Trace*>(data)->doc;
		}
		return 0;
	};
	parser.text = [](MD_TEXTTYPE, const MD_CHAR*, MD_SIZE, void*) { return 0; };
	parser.ref_definition_line = [](const MD_CHAR*, MD_SIZE, void* data) { ++static_cast<Trace*>(data)->definitions; };
	parser.enter_span = parser.leave_span = [](MD_SPANTYPE type, void* detail, void* data) {
		auto& trace = *static_cast<Trace*>(data);
		const int event = trace.events++ / 2;
		const bool image = type == MD_SPAN_IMG;
		if(type != ((event == 0 || event == 2) ? MD_SPAN_IMG : MD_SPAN_A))
		{
			return -1;
		}
		const auto* a = static_cast<const MD_SPAN_A_DETAIL*>(detail);
		const auto* img = static_cast<const MD_SPAN_IMG_DETAIL*>(detail);
		const int slot = image ? img->ref_slot : a->ref_slot;
		const auto& href = image ? img->src : a->href;
		const auto& title = image ? img->title : a->title;
		if(slot != (event < 2 ? trace.expectedSlot : 0) || (!image && (a->is_autolink != 0) != (event == 3)))
		{
			return -1;
		}
		if(slot != 0)
		{
			return !href.text && !href.size && !title.text && !title.size ? 0 : -1;
		}
		const QByteArrayView actual(href.text, href.size);
		if(event < 2)
		{
			return actual == trace.dest && QByteArrayView(title.text, title.size) == "first" ? 0 : -1;
		}
		return actual == (event == 2 ? "direct" : "https://example.org/") ? 0 : -1;
	};
	const auto parse = [&](const QByteArray& bytes, Trace& trace) {
		return md_parse(bytes.constData(), static_cast<MD_SIZE>(bytes.size()), &parser, &trace);
	};
	Trace original{dest};
	QCOMPARE(parse(input, original), 0);
	QCOMPARE(original.events, 8);
	QCOMPARE(original.definitions, 2);
	parser.bind_ref = [](int index, const MD_ATTRIBUTE* href, const MD_ATTRIBUTE* title, void* data) {
		auto& trace = *static_cast<Trace*>(data);
		++trace.binds;
		return index == 0 && QByteArrayView(href->text, href->size) == trace.dest
			&& QByteArrayView(title->text, title->size) == "first" ? 0 : -1;
	};
	Trace local{dest, -1};
	QCOMPARE(parse(input, local), 0);
	QCOMPARE(local.binds, 1);
	QCOMPARE(local.events, original.events);
	Trace collected{dest};
	MD_REF_TABLE* table = nullptr;
	parser.collect_refs = &table;
	QCOMPARE(parse(input, collected), 0);
	std::unique_ptr<MD_REF_TABLE, decltype(&md_free_ref_table)> owner(table, md_free_ref_table);
	QVERIFY(owner);
	QCOMPARE(collected.doc, 2);
	QCOMPARE(collected.definitions, 2);
	QCOMPARE(collected.events, 0);
	QCOMPARE(collected.binds, 1);
	parser.collect_refs = nullptr;
	parser.shared_refs = owner.get();
	Trace borrowed{dest, 1};
	QCOMPARE(parse(cell, borrowed), 0);
	QCOMPARE(borrowed.events, original.events);
	QCOMPARE(borrowed.binds, 0);
	Trace shadowed{dest, 1};
	QCOMPARE(parse(input, shadowed), 0);
	QCOMPARE(shadowed.events, original.events);
	QCOMPARE(shadowed.definitions, 2);
	QCOMPARE(shadowed.binds, 0);
	parser.collect_refs = &table;
	QCOMPARE(parse(input, collected), -1);
	QVERIFY(!table);
	parser.collect_refs = nullptr;
	parser.bind_ref = nullptr;
	QCOMPARE(parse(cell, borrowed), -1);
	parser.shared_refs = nullptr;
	parser.collect_refs = &table;
	QCOMPARE(parse(input, collected), -1);
	QVERIFY(!table);
	parser.bind_ref = [](int, const MD_ATTRIBUTE*, const MD_ATTRIBUTE*, void*) { return -1; };
	QCOMPARE(parse(input, collected), -1);
	QVERIFY(!table);
	parser.bind_ref = [](int index, const MD_ATTRIBUTE*, const MD_ATTRIBUTE*, void*) { return index == 0 ? 0 : -1; };
	const QByteArray partial = "[one]: a&amp;b \"one\ntwo\"\n[two\nlines]: c&amp;d";
	QCOMPARE(parse(partial, collected), -1);
	QVERIFY(!table);
	QCOMPARE(parse(cell, collected), 0);
	QVERIFY(table);
	md_free_ref_table(table);
	md_free_ref_table(nullptr);
}

void TestMarkdownText::previewIdBindsToSource()
{
	const QString mid = u"a:b"_s;
	const QString known = u"a:b:m2:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"_s;
	const auto direct = imageIndex(u"![](abc)"_s, {});
	QCOMPARE(direct.size(), 1);
	QVERIFY(!direct.first().boundSource);
	QCOMPARE(previewId(mid, 2, direct.first()), known);
	const QString cell = u"![x][r] ![][R]"_s;
	const QString longPart(32768, u'中');
	for(bool indexFirst : {true, false})
	{
		const QString src = indexFirst ? u"abc"_s : longPart + u"&(%2F)"_s;
		const QString raw = indexFirst ? u"abc"_s : longPart + u"&amp;\\(%2F\\)"_s;
		const ImageReferences refs{cell + u"\n\n[r]: "_s + raw, raw};
		QTextDocument doc;
		const auto render = [&] { return importMarkdown(&doc, cell, testStyle(), {true, true, refs.pool}).inlineImages; };
		const auto first = indexFirst ? imageIndex(cell, refs) : render();
		const auto second = indexFirst ? render() : imageIndex(cell, refs);
		QCOMPARE(first.size(), 2);
		QCOMPARE(second.size(), 2);
		const auto& anchor = first.first();
		QVERIFY(anchor.boundSource);
		QVERIFY(anchor.boundSource == first.last().boundSource);
		QVERIFY(anchor.boundSource == second.last().boundSource);
		QCOMPARE(anchor.src, src);
		QCOMPARE(previewId(mid, 2, anchor), indexFirst ? known : previewId(mid, 2, src));
		QCOMPARE(previewId(mid, 3, anchor), previewId(mid, 3, src));
		QCOMPARE(previewId(u"other"_s, 2, anchor), previewId(u"other"_s, 2, src));
		auto changed = anchor;
		changed.src[0] = u'z';
		QCOMPARE(previewId(mid, 2, changed), previewId(mid, 2, changed.src));
		QVERIFY(previewId(mid, 2, changed) != previewId(mid, 2, anchor));
		changed.src = QString(64, u'f');
		QCOMPARE(previewId(mid, 2, changed), previewId(mid, 2, changed.src));
		QCOMPARE(refs.stats().definitionBinds, 1ULL);
		QCOMPARE(refs.stats().definitionDigests, 1ULL);
	}
}

void TestMarkdownText::imagesBecomeLinks()
{
	const MarkdownStyle style = testStyle();
	{
		QTextDocument doc;
		importMarkdown(&doc, u"![alt](http://e/a.png)"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"alt"_s);
		const QTextCharFormat fmt = firstCharFormatFor(doc, u"alt"_s);
		QVERIFY(!fmt.isImageFormat());
		QCOMPARE(fmt.anchorHref(), u"http://e/a.png"_s);
	}
	{
		QTextDocument doc;
		importMarkdown(&doc, u"![](http://e/a.png)"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"http://e/a.png"_s);
		const QTextCharFormat fmt = firstCharFormatFor(doc, u"http://e/a.png"_s);
		QVERIFY(!fmt.isImageFormat());
		QCOMPARE(fmt.anchorHref(), u"http://e/a.png"_s);
	}
}

void TestMarkdownText::rawHtmlIsText()
{
	QTextDocument doc;
	const QString raw = u"a <img src=x> <span>y</span>"_s;
	importMarkdown(&doc, raw, testStyle(), ImportContext{});
	QCOMPARE(doc.toPlainText(), raw);
}

void TestMarkdownText::singleTildeStaysLiteral()
{
	const auto hasStrike = [](const QTextCharFormat& fmt) { return fmt.fontStrikeOut(); };
	QTextDocument doc;
	{
		const QString raw = u"R1~R14 清单 ... SQL-1~5 只读核查"_s;
		QCOMPARE(prepareMarkdown(raw, true, true).text, raw);
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		renderMarkdownDocument(doc, u"- R1~R14 与 SQL-1~5"_s);
		QCOMPARE(doc.toPlainText(), u"R1~R14 与 SQL-1~5"_s);
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		renderMarkdownDocument(doc, u"R1~R14\nSQL-1~5"_s);
		QCOMPARE(doc.toPlainText(), u"R1~R14 SQL-1~5"_s);
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		renderMarkdownDocument(doc, u"`R1`~`R14` 与 `SQL-1`~`5`"_s);
		QCOMPARE(doc.toPlainText(), u"R1~R14 与 SQL-1~5"_s);
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		const QString raw = u"范围：~5 到 10~。"_s;
		QCOMPARE(prepareMarkdown(raw, true, true).text, raw);
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		const QString raw = u"“甲”~“乙”与“丙”~“丁”"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		renderMarkdownDocument(doc, u"~~strike~~"_s);
		QCOMPARE(doc.toPlainText(), u"strike"_s);
		QVERIFY(isStrikeAt(doc, u"strike"_s));
	}
	{
		renderMarkdownDocument(doc, u"想要~~“旧方案”~~且保留"_s);
		QCOMPARE(doc.toPlainText(), u"想要“旧方案”且保留"_s);
		QVERIFY(isPlainAt(doc, u"想要"_s));
		QVERIFY(isStrikeAt(doc, u"“旧方案”"_s));
		QVERIFY(isPlainAt(doc, u"且保留"_s));
	}
	{
		renderMarkdownDocument(doc, u"~~旧~值~~"_s);
		QCOMPARE(doc.toPlainText(), u"旧~值"_s);
		QVERIFY(isStrikeAt(doc, u"旧~值"_s));
	}
	{
		renderMarkdownDocument(doc, u"**a ~b** c~"_s);
		QCOMPARE(doc.toPlainText(), u"a ~b c~"_s);
		QVERIFY(isBoldAt(doc, u"a ~b"_s));
		QVERIFY(isPlainAt(doc, u" c~"_s));
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		const QString raw = u"a ~~~foo~~~ b"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		renderMarkdownDocument(doc, u"~~~\na~b~c\n~~~"_s);
		QCOMPARE(doc.toPlainText(), u"a~b~c"_s);
		QVERIFY(firstCharFormatFor(doc, u"a~b~c"_s).fontFixedPitch());
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		renderMarkdownDocument(doc, u"`a~b` 和 `c~d`"_s);
		QCOMPARE(doc.toPlainText(), u"a~b 和 c~d"_s);
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		renderMarkdownDocument(doc, u"[a~b](https://x.example/~u/a~b)"_s);
		QCOMPARE(doc.toPlainText(), u"a~b"_s);
		QCOMPARE(anchorHrefAt(doc, u"a~b"_s), u"https://x.example/~u/a~b"_s);
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		renderMarkdownDocument(doc, u"$a~b$ 与 $c~d$"_s);
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		renderMarkdownDocument(doc, u"\\~a\\~ \\~\\~b\\~\\~"_s);
		QCOMPARE(doc.toPlainText(), u"~a~ ~~b~~"_s);
		QVERIFY(isPlainAt(doc, u"~a~ ~~b~~"_s));
	}
	{
		renderMarkdownDocument(doc, u"| h |\n|---|\n| 范围：~5 到 10~。 |"_s);
		QVERIFY(doc.toPlainText().contains(u"范围：~5 到 10~。"_s));
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
	{
		renderMarkdownDocument(doc, u"## R1~R14 与 SQL-1~5"_s);
		QCOMPARE(doc.toPlainText(), u"R1~R14 与 SQL-1~5"_s);
		QVERIFY(!hasFormatAnywhere(doc, hasStrike));
	}
}

void TestMarkdownText::bareBreakTagBecomesLineBreak()
{
	QTextDocument doc;
	{
		renderMarkdownDocument(doc, u"快速 / 深度思考<br>deepseek-flash"_s);
		QCOMPARE(doc.blockCount(), 1);
		QCOMPARE(lineBreaksIn(doc), qsizetype{1});
		QCOMPARE(doc.toRawText(), u"快速 / 深度思考\u2028deepseek-flash"_s);
	}
	for(const QString& tag : {u"<br>"_s, u"<br/>"_s, u"<br />"_s, u"<BR>"_s, u"<Br >"_s, u"<br\t/>"_s})
	{
		renderMarkdownDocument(doc, u"a"_s + tag + u"b"_s);
		QCOMPARE(doc.blockCount(), 1);
		QCOMPARE(lineBreaksIn(doc), qsizetype{1});
		QCOMPARE(doc.toRawText(), u"a\u2028b"_s);
	}
	{
		renderMarkdownDocument(doc, u"a<br><br>b"_s);
		QCOMPARE(doc.blockCount(), 1);
		QCOMPARE(lineBreaksIn(doc), qsizetype{2});
		QCOMPARE(doc.toRawText(), u"a\u2028\u2028b"_s);
	}
	for(const QString& raw : {u"a<br class=\"x\">b"_s, u"a</br>b"_s, u"a<br/ >b"_s, u"a<brx>b"_s})
	{
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QCOMPARE(lineBreaksIn(doc), qsizetype{0});
	}
	{
		renderMarkdownDocument(doc, u"a<br\n/>b"_s);
		QCOMPARE(lineBreaksIn(doc), qsizetype{0});
		QCOMPARE(doc.toPlainText(), u"a<br />b"_s);
	}
	{
		renderMarkdownDocument(doc, u"<br>"_s);
		QCOMPARE(doc.blockCount(), 1);
		QCOMPARE(lineBreaksIn(doc), qsizetype{1});
		QCOMPARE(doc.toRawText(), u"\u2028"_s);
	}
}

void TestMarkdownText::whitelistedInlineTagsFormat()
{
	const MarkdownStyle style = testStyle();
	const auto isUnderline = [](const QTextCharFormat& fmt) { return fmt.fontUnderline(); };
	const auto isSuper = [](const QTextCharFormat& fmt) {
		return fmt.verticalAlignment() == QTextCharFormat::AlignSuperScript;
	};
	const auto isSub = [](const QTextCharFormat& fmt) {
		return fmt.verticalAlignment() == QTextCharFormat::AlignSubScript;
	};
	QTextDocument doc;
	{
		importMarkdown(&doc, u"<b>粗</b><strong>体</strong>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"粗体"_s);
		QVERIFY(isBoldAt(doc, u"粗"_s));
		QVERIFY(isBoldAt(doc, u"体"_s));
	}
	{
		importMarkdown(&doc, u"<i>a</i><em>b</em>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"ab"_s);
		QVERIFY(isItalicAt(doc, u"a"_s));
		QVERIFY(isItalicAt(doc, u"b"_s));
	}
	{
		importMarkdown(&doc, u"<u>c</u><ins>d</ins>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"cd"_s);
		QVERIFY(hasFormatOver(doc, u"c"_s, isUnderline));
		QVERIFY(hasFormatOver(doc, u"d"_s, isUnderline));
	}
	{
		importMarkdown(&doc, u"<s>e</s><del>f</del>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"ef"_s);
		QVERIFY(isStrikeAt(doc, u"e"_s));
		QVERIFY(isStrikeAt(doc, u"f"_s));
	}
	{
		importMarkdown(&doc, u"x<sup>2</sup> H<sub>2</sub>O"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"x2 H2O"_s);
		QVERIFY(hasFormatOver(doc, u"2"_s, isSuper, 1));
		QVERIFY(hasFormatOver(doc, u"2"_s, isSub, 4));
	}
	{
		importMarkdown(&doc, u"<code>a*b*</code>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"ab"_s);
		const QTextCharFormat fmtA = firstCharFormatFor(doc, u"a"_s);
		const QTextCharFormat fmtB = firstCharFormatFor(doc, u"b"_s);
		QVERIFY(fmtA.fontFixedPitch());
		QCOMPARE(fmtA.background().color(), style.codeBackground);
		QVERIFY(!fmtA.fontItalic());
		QVERIFY(fmtB.fontFixedPitch());
		QCOMPARE(fmtB.background().color(), style.codeBackground);
		QVERIFY(fmtB.fontItalic());
	}
	{
		importMarkdown(&doc, u"<kbd>Ctrl</kbd>+<kbd>C</kbd>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"Ctrl+C"_s);
		QVERIFY(firstCharFormatFor(doc, u"Ctrl"_s).fontFixedPitch());
		QCOMPARE(firstCharFormatFor(doc, u"Ctrl"_s).background().color(), style.codeBackground);
		QVERIFY(!firstCharFormatFor(doc, u"+"_s).fontFixedPitch());
		QVERIFY(firstCharFormatFor(doc, u"C"_s).fontFixedPitch());
		QCOMPARE(firstCharFormatFor(doc, u"C"_s).background().color(), style.codeBackground);
	}
	{
		importMarkdown(&doc, u"<mark>hi</mark>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"hi"_s);
		const QTextCharFormat fmt = firstCharFormatFor(doc, u"hi"_s);
		QVERIFY(fmt.background().style() != Qt::NoBrush);
		QCOMPARE(fmt.background().color(), style.markBackground);
	}
	{
		importMarkdown(&doc, u"<B>x</b> <STRONG>y</strong>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"x y"_s);
		QVERIFY(isBoldAt(doc, u"x"_s));
		QVERIFY(isBoldAt(doc, u"y"_s));
	}
	{
		importMarkdown(&doc, u"<b><i>x</i></b>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"x"_s);
		QVERIFY(isBoldAt(doc, u"x"_s));
		QVERIFY(isItalicAt(doc, u"x"_s));
	}
	{
		importMarkdown(&doc, u"<b>a\nb</b>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"a b"_s);
		QVERIFY(isBoldAt(doc, u"a b"_s));
	}
	{
		importMarkdown(&doc, u"[<b>a</b>](https://x.example)"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"a"_s);
		QVERIFY(isBoldAt(doc, u"a"_s));
		QCOMPARE(anchorHrefAt(doc, u"a"_s), u"https://x.example"_s);
	}
	{
		importMarkdown(&doc, u"- <b>a</b>\n\n# <u>t</u>"_s, style, ImportContext{});
		QCOMPARE(doc.toPlainText(), u"a\nt"_s);
		QVERIFY(isBoldAt(doc, u"a"_s));
		QVERIFY(hasFormatOver(doc, u"t"_s, isUnderline));
	}
}

void TestMarkdownText::unmatchedAndForeignTagsStayLiteral()
{
	const auto isBold = [](const QTextCharFormat& fmt) { return fmt.fontWeight() >= QFont::Bold; };
	const auto isItalic = [](const QTextCharFormat& fmt) { return fmt.fontItalic(); };
	const auto isUnderline = [](const QTextCharFormat& fmt) { return fmt.fontUnderline(); };
	const auto hasBg = [](const QTextCharFormat& fmt) { return fmt.background().style() != Qt::NoBrush; };
	QTextDocument doc;
	{
		const QString raw = u"<b>x</strong>"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
	}
	{
		const QString raw = u"hello <u>world"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(!hasFormatAnywhere(doc, isUnderline));
	}
	{
		const QString raw = u"</b> 把 <b> 改成 <strong>"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
	}
	{
		renderMarkdownDocument(doc, u"用 <b> 和 </b> 包住"_s);
		QCOMPARE(doc.toPlainText(), u"用  和  包住"_s);
		QVERIFY(isPlainAt(doc, u"用 "_s));
		QVERIFY(isBoldAt(doc, u" 和 "_s));
		QVERIFY(isPlainAt(doc, u" 包住"_s));
	}
	{
		renderMarkdownDocument(doc, u"<b><i>x</b></i>"_s);
		QCOMPARE(doc.toPlainText(), u"<i>x</i>"_s);
		QVERIFY(isBoldAt(doc, u"<i>x"_s));
		QVERIFY(isPlainAt(doc, u"</i>"_s));
		QVERIFY(!hasFormatAnywhere(doc, isItalic));
	}
	{
		renderMarkdownDocument(doc, u"**<b>x**</b>"_s);
		QCOMPARE(doc.toPlainText(), u"<b>x</b>"_s);
		QVERIFY(isBoldAt(doc, u"<b>x"_s));
		QVERIFY(isPlainAt(doc, u"</b>"_s));
	}
	{
		renderMarkdownDocument(doc, u"<b>a\n\nb</b>"_s);
		QCOMPARE(doc.toPlainText(), u"<b>a\nb</b>"_s);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
	}
	for(const QString& raw : {
			u"<b class=\"x\">y</b>"_s,
			u"<b onclick=alert(1)>y</b>"_s,
			u"<mark style=\"color:red\">y</mark>"_s,
			u"<b >y</b>"_s,
		})
	{
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
		QVERIFY(!hasFormatAnywhere(doc, hasBg));
	}
	{
		const QString raw = u"<script>x</script><span>y</span><a>z</a><div>w</div><img src=x>"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QCOMPARE(imagesInDocument(doc), 0);
	}
	{
		renderMarkdownDocument(doc, u"`<b>x</b>`"_s);
		QCOMPARE(doc.toPlainText(), u"<b>x</b>"_s);
		QVERIFY(firstCharFormatFor(doc, u"<b>x</b>"_s).fontFixedPitch());
		QVERIFY(!hasFormatAnywhere(doc, isBold));
	}
	{
		renderMarkdownDocument(doc, u"```\n<b>x</b>\n```\n\n    <u>y</u>\n"_s);
		QCOMPARE(doc.toPlainText(), u"<b>x</b>\n<u>y</u>"_s);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
		QVERIFY(!hasFormatAnywhere(doc, isUnderline));
	}
	{
		renderMarkdownDocument(doc, u"\\<b>x\\</b>"_s);
		QCOMPARE(doc.toPlainText(), u"<b>x</b>"_s);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
	}
	{
		renderMarkdownDocument(doc, u"&lt;b&gt;x&lt;/b&gt;"_s);
		QCOMPARE(doc.toPlainText(), u"<b>x</b>"_s);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
	}
	{
		const QString raw = u"<!-- <b>x</b> <br> -->"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
		QCOMPARE(lineBreaksIn(doc), qsizetype{0});
	}
	{
		renderMarkdownDocument(doc, u"<!-- note\n<b>\n<br>\n-->"_s);
		QCOMPARE(doc.toPlainText(), u"<!-- note <b> <br> -->"_s);
		QVERIFY(!hasFormatAnywhere(doc, isBold));
		QCOMPARE(lineBreaksIn(doc), qsizetype{0});
	}
	{
		const QString raw = u"<constructor>x</constructor>"_s;
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
	}
}

void TestMarkdownText::inlineTagsKeepMathAnchors()
{
	QTextDocument doc;
	const ImportResult res = importMarkdown(&doc, u"a <b>$x^2$</b> b"_s, testStyle(), ImportContext{});
	QCOMPARE(res.inlineMath.size(), 1);
	QCOMPARE(res.inlineMath.at(0).tex, u"x^2"_s);
	QCOMPARE(doc.toPlainText().mid(res.inlineMath.at(0).start, res.inlineMath.at(0).length), u"x²"_s);
	QCOMPARE(res.inlineMath.at(0).start, 2);
	QCOMPARE(res.inlineMath.at(0).length, 2);
	QVERIFY(firstCharFormatFor(doc, u"x²"_s).fontWeight() >= QFont::Bold);
}

void TestMarkdownText::tableCellsUseInlineTags()
{
	QTextDocument doc;
	importMarkdown(&doc, u"| A | B | C |\n|---|---|---|\n| <b>x</b> | <u>y | 快速<br>flash |"_s, testStyle(), ImportContext{});
	QTextTable* table = nullptr;
	for(QTextFrame* frame : doc.rootFrame()->childFrames())
	{
		if(auto* candidate = qobject_cast<QTextTable*>(frame))
		{
			table = candidate;
			break;
		}
	}
	QVERIFY(table != nullptr);
	const auto cellBlock = [table](int row, int col) {
		return table->cellAt(row, col).firstCursorPosition().block();
	};
	const QTextBlock c0 = cellBlock(1, 0);
	QCOMPARE(c0.text(), u"x"_s);
	QVERIFY(c0.begin().fragment().charFormat().fontWeight() >= QFont::Bold);
	const QTextBlock c1 = cellBlock(1, 1);
	QCOMPARE(c1.text(), u"<u>y"_s);
	QVERIFY(!c1.begin().fragment().charFormat().fontUnderline());
	const QTextBlock c2 = cellBlock(1, 2);
	QCOMPARE(c2.text(), u"快速\u2028flash"_s);
}

void TestMarkdownText::entitiesDecode()
{
	QTextDocument doc;
	importMarkdown(&doc, u"&amp; &copy; &#x1F600; &#0; &bogus;"_s, testStyle(), ImportContext{});
	QCOMPARE(doc.toPlainText(), u"& © 😀 \uFFFD &bogus;"_s);
}

void TestMarkdownText::nullCharBecomesReplacement()
{
	QTextDocument doc;
	const QString input = u"a"_s + QChar(u'\0') + u"b"_s;
	importMarkdown(&doc, input, testStyle(), ImportContext{});
	QCOMPARE(doc.toPlainText(), u"a\uFFFDb"_s);
}

void TestMarkdownText::tablesRender()
{
	QTextDocument doc;
	importMarkdown(&doc, u"|a|b|\n|-|-|\n|1|2|"_s, testStyle(), ImportContext{});
	QList<QTextTable*> tables;
	for(QTextFrame* frame : doc.rootFrame()->childFrames())
	{
		if(auto* table = qobject_cast<QTextTable*>(frame))
		{
			tables.append(table);
		}
	}
	QCOMPARE(tables.size(), 1);
	QTextTable* table = tables.constFirst();
	QCOMPARE(table->rows(), 2);
	QCOMPARE(table->columns(), 2);
	QVERIFY(firstCharFormatFor(doc, u"a"_s).fontWeight() >= QFont::Bold);
	QVERIFY(firstCharFormatFor(doc, u"b"_s).fontWeight() >= QFont::Bold);
	QVERIFY(firstCharFormatFor(doc, u"1"_s).fontWeight() < QFont::Bold);
	QVERIFY(firstCharFormatFor(doc, u"2"_s).fontWeight() < QFont::Bold);
}

void TestMarkdownText::listsAndTasks()
{
	const MarkdownStyle style = testStyle();
	{
		QTextDocument doc;
		importMarkdown(&doc, u"- outer\n  - inner"_s, style, ImportContext{});
		const QTextBlock b0 = doc.findBlockByNumber(0);
		const QTextBlock b1 = doc.findBlockByNumber(1);
		QVERIFY(b0.textList() != nullptr);
		QVERIFY(b1.textList() != nullptr);
		QCOMPARE(b0.textList()->format().indent(), 1);
		QCOMPARE(b1.textList()->format().indent(), 2);
	}
	{
		QTextDocument doc;
		importMarkdown(&doc, u"3. x\n4. y"_s, style, ImportContext{});
		const QTextBlock b0 = doc.findBlockByNumber(0);
		QVERIFY(b0.textList() != nullptr);
		QCOMPARE(b0.textList()->format().style(), QTextListFormat::ListDecimal);
		QCOMPARE(b0.textList()->format().start(), 3);
	}
	{
		QTextDocument doc;
		importMarkdown(&doc, u"- [ ] todo\n- [x] done"_s, style, ImportContext{});
		const QTextBlock b0 = doc.findBlockByNumber(0);
		const QTextBlock b1 = doc.findBlockByNumber(1);
		QCOMPARE(b0.blockFormat().marker(), QTextBlockFormat::MarkerType::Unchecked);
		QCOMPARE(b1.blockFormat().marker(), QTextBlockFormat::MarkerType::Checked);
		QVERIFY(!b0.blockFormat().hasProperty(TaskMarkProperty));
		QVERIFY(!b1.blockFormat().hasProperty(TaskMarkProperty));
	}
	{
		QTextDocument doc;
		const auto input = u"- [X] done\n- [~]\t **进行** [link](here) $x$\n  - [-] ![图](img)\n- [ ] pending"_s;
		const auto result = importMarkdown(&doc, input, style, importContextFor(input));
		QCOMPARE(doc.toPlainText(), u"done\n进行 link x\n图\npending"_s);
		QCOMPARE(doc.firstBlock().blockFormat().marker(), QTextBlockFormat::MarkerType::Checked);
		QVERIFY(!doc.firstBlock().blockFormat().hasProperty(TaskMarkProperty));
		QCOMPARE(doc.lastBlock().blockFormat().marker(), QTextBlockFormat::MarkerType::Unchecked);
		QVERIFY(!doc.lastBlock().blockFormat().hasProperty(TaskMarkProperty));
		const auto progress = doc.findBlockByNumber(1);
		const auto cancelled = doc.findBlockByNumber(2);
		QCOMPARE(progress.blockFormat().marker(), QTextBlockFormat::MarkerType::Unchecked);
		QCOMPARE(cancelled.blockFormat().marker(), QTextBlockFormat::MarkerType::Unchecked);
		QCOMPARE(progress.blockFormat().intProperty(TaskMarkProperty), static_cast<int>('~'));
		QCOMPARE(cancelled.blockFormat().intProperty(TaskMarkProperty), static_cast<int>('-'));
		QVERIFY(cancelled.textList() && cancelled.textList()->format().indent() == 2);
		QVERIFY(isBoldAt(doc, u"进行"_s));
		QCOMPARE(anchorHrefAt(doc, u"link"_s), u"here"_s);
		QVERIFY(!firstCharFormatFor(doc, u"图"_s).fontStrikeOut());
		QCOMPARE(result.inlineMath.size(), 1);
		QCOMPARE(result.inlineImages.size(), 1);
	}
	{
		QTextDocument doc;
		renderMarkdownDocument(doc, u"> 1. [-] [~] second\n>\n>    continuation\n>\n> 2. [~] next"_s);
		QCOMPARE(doc.toPlainText(), u"[~] second\ncontinuation\nnext"_s);
		QCOMPARE(doc.firstBlock().blockFormat().intProperty(TaskMarkProperty), static_cast<int>('-'));
		QVERIFY(!doc.findBlockByNumber(1).blockFormat().hasProperty(TaskMarkProperty));
		QCOMPARE(doc.lastBlock().blockFormat().intProperty(TaskMarkProperty), static_cast<int>('~'));
	}
	for(const auto& input : QStringList{QString(), u"- ["_s, u"- [~"_s, u"- [~]"_s, u"- [-]  \t"_s,
	                                  u"- [~] \r\n  text"_s, u"plain [~] text"_s, u"[~] not a list"_s,
	                                  u"- middle [-] text"_s, u"- start\n\n  [~] continuation"_s,
	                                  u"- \\[~] escaped"_s, u"- [~](url)"_s, u"- [-][ref]\n\n[ref]: url"_s,
	                                  u"- [~]foo"_s, u"- [?] text"_s, u"- ~~strike~~"_s, u"- `[~] code`"_s,
	                                  u"    - [~] code"_s, u"```\n- [-] code\n```"_s})
	{
		QTextDocument doc;
		renderMarkdownDocument(doc, input);
		for(auto block = doc.begin(); block.isValid(); block = block.next())
		{
			QVERIFY2(!block.blockFormat().hasProperty(TaskMarkProperty), qPrintable(input));
			QCOMPARE(block.blockFormat().marker(), QTextBlockFormat::MarkerType::NoMarker);
		}
	}
}

void TestMarkdownText::embeddedCodeKeepsSource()
{
	auto style = testStyle();
	style.embedCodeBlocks = true;
	const auto check = [&](const QString& input, const QString& expected) {
		QTextDocument doc;
		const auto result = importMarkdown(&doc, input, style, importContextFor(input));
		QCOMPARE(result.codeBlocks.size(), 1);
		const auto& code = result.codeBlocks.first();
		QCOMPARE(code.text, expected);
		QCOMPARE(doc.characterAt(code.start), QChar(u'\u200B'));
		QVERIFY(!doc.findBlock(code.start).blockFormat().hasProperty(TaskMarkProperty));
		QVERIFY(result.inlineImages.isEmpty());
		QVERIFY(result.inlineMath.isEmpty());
		QVERIFY(imageIndex(input, ImageReferences(input, u"rev"_s)).isEmpty());
		const auto plain = importMarkdown(&doc, input, testStyle(), importContextFor(input));
		QVERIFY(plain.codeBlocks.isEmpty());
		QVERIFY(doc.toPlainText().contains(expected));
	};
	check(u"```text\r\n\tfirst\r\n\r\n  end  \r\n```"_s, u"\tfirst\n\n  end  "_s);
	check(u"    \tcode\n\t\tnext"_s, u"\tcode\n\tnext"_s);
	check(u"> ```\n> \tx\ty\n> $x$ ![alt](fake)\n> ```"_s, u"\tx\ty\n$x$ ![alt](fake)"_s);
	check(u"- ~~~\n  \tfirst\n\t\tsecond\n  ~~~"_s, u"\tfirst\n  \tsecond"_s);
	check(u"> - ```\n>   - [~] $x$ ![alt](fake)\n>   ```"_s, u"- [~] $x$ ![alt](fake)"_s);
	check(u"- > ```\n  > $x$ ![a](fake)"_s, u"$x$ ![a](fake)"_s);
	check(u"```\n```"_s, QString());

	const QString input = u"> ~~~\n> ![hidden](fake) $a$\n\n`inline` $b$ ![real](real)"_s;
	QTextDocument doc;
	const auto result = importMarkdown(&doc, input, style, importContextFor(input));
	QCOMPARE(result.codeBlocks.size(), 1);
	QCOMPARE(result.codeBlocks.first().text, u"![hidden](fake) $a$"_s);
	QCOMPARE(result.inlineMath.size(), 1);
	QCOMPARE(result.inlineMath.first().tex, u"b"_s);
	QVERIFY(firstCharFormatFor(doc, u"inline"_s).fontFixedPitch());
	const auto index = imageIndex(input, ImageReferences(input, u"rev"_s));
	QCOMPARE(index.size(), 1);
	QCOMPARE(result.inlineImages.size(), 1);
	QCOMPARE(result.inlineImages.first().src, index.first().src);
	QCOMPARE(index.first().src, u"real"_s);
}

void TestMarkdownText::blockquoteColorAndLevel()
{
	const MarkdownStyle style = testStyle();
	QTextDocument doc;
	importMarkdown(&doc, u"> outer\n>\n> > inner"_s, style, ImportContext{});
	const QTextBlock b0 = doc.findBlockByNumber(0);
	const QTextBlock b1 = doc.findBlockByNumber(1);
	QCOMPARE(b0.blockFormat().intProperty(QTextFormat::BlockQuoteLevel), 1);
	QCOMPARE(b1.blockFormat().intProperty(QTextFormat::BlockQuoteLevel), 2);
	QCOMPARE(firstCharFormatFor(doc, u"outer"_s).foreground().color(), style.quoteColor);
	QCOMPARE(firstCharFormatFor(doc, u"inner"_s).foreground().color(), style.quoteColor);
}

void TestMarkdownText::inlineMathAnchors()
{
	const MarkdownStyle style = testStyle();
	{
		QTextDocument doc;
		const ImportResult res = importMarkdown(&doc, u"a $x^2$ b"_s, style, ImportContext{});
		QCOMPARE(res.inlineMath.size(), 1);
		QCOMPARE(res.inlineMath.at(0).tex, u"x^2"_s);
		QCOMPARE(doc.toPlainText().mid(res.inlineMath.at(0).start, res.inlineMath.at(0).length), u"x²"_s);
		QCOMPARE(res.inlineMath.at(0).start, 2);
		QCOMPARE(res.inlineMath.at(0).length, 2);
	}
	{
		QTextDocument doc;
		const ImportResult res = importMarkdown(&doc, u"$a_1 b_2$"_s, style, ImportContext{});
		QCOMPARE(res.inlineMath.size(), 1);
		QVERIFY(isPlainAt(doc, doc.toPlainText()));
	}
	{
		QTextDocument doc;
		QVERIFY(importMarkdown(&doc, u"$5 and $10"_s, style, ImportContext{}).inlineMath.isEmpty());
		QVERIFY(importMarkdown(&doc, u"`$x$`"_s, style, ImportContext{}).inlineMath.isEmpty());
	}
}

void TestMarkdownText::cjkSentinelNeverInDocument()
{
	QTextDocument doc;
	const QString raw = u"想要**“一”**和*“二”*吗"_s;
	importMarkdown(&doc, raw, testStyle(), importContextFor(raw));
	QVERIFY(!doc.toPlainText().contains(CjkEmphasisSentinel));
	QVERIFY(isBoldAt(doc, u"“一”"_s));
	QVERIFY(isItalicAt(doc, u"“二”"_s));
}

void TestMarkdownText::sourceSentinelPreserved()
{
	QTextDocument doc;
	const QString raw = u"想要**“一”**"_s + QString(1, CjkEmphasisSentinel) + u"吗"_s;
	const ImportContext ctx = importContextFor(raw);
	QVERIFY(!ctx.cjkEmphasis);
	importMarkdown(&doc, raw, testStyle(), ctx);
	QVERIFY(doc.toPlainText().contains(CjkEmphasisSentinel));
}

void TestMarkdownText::appendEqualsFullImport()
{
	const MarkdownStyle style = testStyle();
	const QStringList corpora{
		u"# H1\n\nParagraph with **bold**, *em*, ~~del~~, `code`, and [link](https://example.com).\n\n## H2\n\nSecond paragraph."_s,
		u"- item 1\n  - nested 1\n  - nested 2\n- item 2\n\n3. third\n4. fourth\n\nAfter lists."_s,
		u"- [ ] unchecked\n\n  continuation para\n\n- [x] checked\n\nDone."_s,
		u"> Outer quote\n>\n> > Nested quote with **bold**\n\nOutside quote."_s,
		u"Before table\n\n| Name | Value | Notes |\n| :--- | :---: | ---: |\n| alpha | `x` | **1** |\n| beta | 2 | *ok* |\n\nAfter table"_s,
		u"Intro\n\n```cpp\nint main() {\n\n\treturn 0;\n}\n```\n\n    indented line 1\n    indented line 2\n\nOutro"_s,
		u"Inline $x^2$ and \\(\\alpha + \\beta\\) and $5 and $10.\n\n$$\na + b\n\nc + d\n$$\n\nEnd."_s,
		u"想要**“一”**和*“二”*吗\n\n**注意，**这里要改\n\n~~“删除线”~~和“正常”。"_s,
		u"&amp; &copy; &#x1F600; ![alt](http://e/a.png) ![](http://e/b.png) <b>raw</b>\n\n---\n\nFinal."_s,
		u"# Mix\r\n\r\n- item\r\n\r\n  > quoted in list\r\n\r\n|a|b|\r\n|-|-|\r\n|1|2|\r\n\r\nTail paragraph."_s,
		u"- R1~R14 清单\n- SQL-1~5 只读核查\n\n范围：~5 到 10~。~~删除~~保留\n\n<b>粗</b> <u>下划线</u> x<sup>2</sup> <mark>高亮</mark> hello <u>world\n\n| 模式 | 说明 |\n|---|---|\n| 快速<br>flash | <kbd>Ctrl</kbd> |\n\na<br/>b <b><i>x</b></i>"_s,
	};

	for(const QString& corpus : corpora)
	{
		QTextDocument fullDoc;
		const ImportContext fullCtx = importContextFor(corpus);
		importMarkdown(&fullDoc, corpus, style, fullCtx);

		QTextDocument streamDoc;
		qsizetype committedOffset = 0;
		int tailBlockNumber = 0;
		for(qsizetype len = 1; len <= corpus.size(); ++len)
		{
			const QStringView prefix = QStringView(corpus).left(len);
			const ImportContext ctx = importContextFor(prefix);
			const qsizetype newCommit = findSafeCommitOffset(prefix);
			if(newCommit > committedOffset)
			{
				const QStringView delta = prefix.sliced(committedOffset, newCommit - committedOffset);
				const ImportResult committed = appendMarkdown(&streamDoc, tailBlockNumber, delta, style, ctx);
				committedOffset = newCommit;
				tailBlockNumber = committed.nextBlockNumber;
			}
			const QStringView tail = prefix.sliced(committedOffset);
			if(!tail.isEmpty() || tailBlockNumber < streamDoc.blockCount())
			{
				appendMarkdown(&streamDoc, tailBlockNumber, tail, style, ctx);
			}
		}
		QCOMPARE(documentSignature(streamDoc), documentSignature(fullDoc));
	}

	auto embedded = style;
	embedded.embedCodeBlocks = true;
	const QString sample = u"- [~] **进行中**\n  - [-] stop\n- [X] ok\n\n> ```\n> a\tb\n> $x$\n> ```\n\n正文 `wrap`\n\n    code\n\n~~~\n- [~] x\n\nend\n~~~\n\nafter"_s;
	QTextDocument stream;
	qsizetype offset = 0;
	int firstTail = 0;
	QList<refgui::session::CodeAnchor> committedCode;
	for(qsizetype len = 1; len <= sample.size(); ++len)
	{
		const auto prefix = QStringView(sample).first(len);
		const auto context = importContextFor(prefix);
		const auto tail = prefix.sliced(offset);
		const auto delta = findSafeCommitOffset(tail);
		if(delta > 0)
		{
			const auto part = appendMarkdown(&stream, firstTail, tail.first(delta), embedded, context);
			committedCode.append(part.codeBlocks);
			firstTail = part.nextBlockNumber;
			offset += delta;
		}
		const auto rest = appendMarkdown(&stream, firstTail, tail.sliced(delta), embedded, context);
		const auto actual = committedCode + rest.codeBlocks;
		QTextDocument whole;
		const auto full = importMarkdown(&whole, prefix, embedded, context);
		QCOMPARE(documentSignature(stream), documentSignature(whole));
		QCOMPARE(actual.size(), full.codeBlocks.size());
		for(qsizetype i = 0; i < actual.size(); ++i)
		{
			QCOMPARE(actual.at(i).start, full.codeBlocks.at(i).start);
			QCOMPARE(actual.at(i).text, full.codeBlocks.at(i).text);
		}
	}
}

void TestMarkdownText::tailIsolatedFromPreviousBlock()
{
	const MarkdownStyle style = testStyle();
	QTextDocument doc;
	const ImportResult committed = importMarkdown(&doc, u"# H\n\n- a\n\n"_s, style, ImportContext{});
	const auto empty = appendMarkdown(&doc, committed.nextBlockNumber, u">"_s, style, ImportContext{});
	QCOMPARE(doc.blockCount(), committed.nextBlockNumber);
	QCOMPARE(empty.nextBlockNumber, committed.nextBlockNumber);
	QVERIFY(doc.lastBlock().textList());
	appendMarkdown(&doc, committed.nextBlockNumber, u"p"_s, style, ImportContext{});
	const QTextBlock tailBlock = doc.lastBlock();
	QCOMPARE(tailBlock.text(), u"p"_s);
	QCOMPARE(tailBlock.blockFormat().headingLevel(), 0);
	QVERIFY(tailBlock.textList() == nullptr);
	appendMarkdown(&doc, committed.nextBlockNumber, u"> "_s, style, ImportContext{});
	QCOMPARE(doc.blockCount(), committed.nextBlockNumber);
	QVERIFY(doc.lastBlock().textList());

	const auto table = importMarkdown(&doc, u"| a | b |\n|---|---|\n| 1 | 2 |\n\n"_s, style, ImportContext{});
	const auto before = documentSignature(doc);
	appendMarkdown(&doc, table.nextBlockNumber, u">"_s, style, ImportContext{});
	QCOMPARE(documentSignature(doc), before);
}

QTEST_MAIN(TestMarkdownText)
#include "tst_markdown_text.moc"
