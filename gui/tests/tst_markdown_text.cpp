#include "session/markdown_text.h"

#include <QGuiApplication>
#include <QRandomGenerator>
#include <QTextBlock>
#include <QTextDocument>
#include <QTextFragment>
#include <QtTest>

using namespace Qt::StringLiterals;
using refgui::session::markdownForDisplay;
using refgui::session::prepareInlineMath;
using refgui::session::PreparedInlineMath;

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
};

void TestMarkdownText::turnsImagesIntoLinks()
{
	QCOMPARE(markdownForDisplay(u"![logo](http://example.com/a.png)"_s), u"[logo](http://example.com/a.png)"_s);
	QCOMPARE(markdownForDisplay(u"a ![x][ref] b"_s), u"a [x][ref] b"_s);
	QCOMPARE(markdownForDisplay(u"![](http://example.com/a.png \"t\")"_s), u"[](http://example.com/a.png \"t\")"_s);
}

void TestMarkdownText::escapesTagsAndComments()
{
	QCOMPARE(markdownForDisplay(u"<img src=\"http://example.com/x\">"_s), u"\\<img src=\"http://example.com/x\">"_s);
	QCOMPARE(markdownForDisplay(u"</div><!-- c --><?x?>"_s), u"\\</div>\\<!-- c -->\\<?x?>"_s);
}

void TestMarkdownText::leavesCodeSpansAlone()
{
	QCOMPARE(markdownForDisplay(u"use `<img>` and ``![x](y)`` here"_s), u"use `<img>` and ``![x](y)`` here"_s);
	// An unclosed span is only a run of backticks.
	QCOMPARE(markdownForDisplay(u"`<b>"_s), u"`\\<b>"_s);
	// Backticks the renderer could pair with a later run, in another paragraph, are escaped.
	QCOMPARE(markdownForDisplay(u"`<b>\n\n`"_s), u"\\`\\<b>\n\n`"_s);
}

void TestMarkdownText::leavesPlainTextAlone()
{
	const QString text = u"Wow! 1 < 2 and a<b is not a tag, 3 <= 4.\n\n- item\n- [link](http://example.com)"_s;
	QCOMPARE(markdownForDisplay(text), u"Wow! 1 < 2 and a\\<b is not a tag, 3 <= 4.\n\n- item\n- [link](http://example.com)"_s);
}

void TestMarkdownText::keepsEscapedCharacters()
{
	QCOMPARE(markdownForDisplay(u"\\<b> \\![x](y)"_s), u"\\<b> \\![x](y)"_s);
	QCOMPARE(markdownForDisplay(u"trailing \\"_s), u"trailing \\"_s);
}

void TestMarkdownText::leavesFencedBlocksAlone()
{
	const QString fenced = u"```cpp\nstd::vector<int> x; ![a](b)\n```\n"_s;
	QCOMPARE(markdownForDisplay(fenced), fenced);
	const QString tilde = u"~~~\n<b>x</b>\n~~~\n"_s;
	QCOMPARE(markdownForDisplay(tilde), tilde);
	// A longer fence is closed by a fence at least as long, not by a shorter one.
	const QString longer = u"````\n```\n<b>\n````\n"_s;
	QCOMPARE(markdownForDisplay(longer), longer);
	// The other kind of fence inside does not close it.
	const QString mixed = u"```\n~~~\n<b>\n```\n"_s;
	QCOMPARE(markdownForDisplay(mixed), mixed);
}

void TestMarkdownText::leavesUnclosedFencesAlone()
{
	QCOMPARE(markdownForDisplay(u"```cpp\nstd::vector<int> x"_s), u"```cpp\nstd::vector<int> x"_s);
	QCOMPARE(markdownForDisplay(u"text <b>\n\n~~~\n<i>"_s), u"text \\<b>\n\n~~~\n<i>"_s);
	// Backticks in the info string make it a code span, not a fence.
	QCOMPARE(markdownForDisplay(u"```a``` <b>"_s), u"```a``` \\<b>"_s);
}

void TestMarkdownText::leavesIndentedBlocksAlone()
{
	QCOMPARE(markdownForDisplay(u"Example:\n\n    indented <int>\n    more <b>\n"_s), u"Example:\n\n    indented <int>\n    more <b>\n"_s);
	QCOMPARE(markdownForDisplay(u"\tx <int>"_s), u"\tx <int>"_s);
	// Four spaces under a paragraph continue it.
	QCOMPARE(markdownForDisplay(u"para\n    <b>"_s), u"para\n    \\<b>"_s);
	// A blank line inside the block does not end it.
	QCOMPARE(markdownForDisplay(u"\n    <a>\n\n    <b>\n"_s), u"\n    <a>\n\n    <b>\n"_s);
}

void TestMarkdownText::leavesFencesInListsAlone()
{
	const QString fenced = u"- item\n\n  ```\n  <b>\n  ```\n- next <b>"_s;
	QCOMPARE(markdownForDisplay(fenced), u"- item\n\n  ```\n  <b>\n  ```\n- next \\<b>"_s);
	const QString deeper = u"1. item\n\n       ```\n       <b>"_s;
	QCOMPARE(markdownForDisplay(deeper), deeper);
	// Four spaces inside a list item that are only its content are not code.
	QCOMPARE(markdownForDisplay(u"- item\n\n    <b>"_s), u"- item\n\n    \\<b>"_s);
}

void TestMarkdownText::goesBackToTextAfterCode()
{
	QCOMPARE(markdownForDisplay(u"```\n<a>\n```\n<b> and `<c>`\n\n    <d>\n\n<e>"_s),
	         u"```\n<a>\n```\n\\<b> and `<c>`\n\n    <d>\n\n\\<e>"_s);
}

namespace
{

// The images the Markdown renderer makes of `markdown`.
int imagesRendered(const QString& markdown)
{
	QTextDocument document;
	document.setMarkdown(markdown);
	int images = 0;
	for(QTextBlock block = document.begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			images += it.fragment().charFormat().isImageFormat() ? 1 : 0;
		}
	}
	return images;
}

} // namespace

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
		QVERIFY2(imagesRendered(markdownForDisplay(text)) == 0, qPrintable(text));
	}
	// The same line is still a span.
	QCOMPARE(markdownForDisplay(u"`![x](y)` and ``<b>``"_s), u"`![x](y)` and ``<b>``"_s);
}

// Compares what the renderer makes of random mixes of the Markdown pieces that matter: whatever the
// order, no picture comes out of text that went through markdownForDisplay.
void TestMarkdownText::leavesNoImageForTheRendererWhateverTheText()
{
	const QStringList pieces{u"`"_s, u"``"_s, u"```"_s, u"~~~"_s, u"![x](http://example.com/a.png)"_s, u"![x][r]"_s, u"\n"_s, u"\n\n"_s, u"- "_s,
	                         u"1. "_s, u"> "_s, u"    "_s, u"\t"_s, u"# "_s, u"<b>"_s, u"<img src=u>"_s, u"x"_s, u" "_s, u"\\"_s, u"["_s, u"]"_s, u"(u)"_s, u"*"_s, u"!"_s};
	constexpr quint32 Seed = 20240131;
	constexpr int Iterations = 4000;
	constexpr int MaxPieces = 14;
	QRandomGenerator random(Seed);
	for(int i = 0; i < Iterations; ++i)
	{
		QString text;
		const int count = 1 + random.bounded(MaxPieces);
		for(int piece = 0; piece < count; ++piece)
		{
			text += pieces.at(random.bounded(static_cast<int>(pieces.size())));
		}
		QVERIFY2(imagesRendered(markdownForDisplay(text)) == 0, qPrintable(u"%1: %2"_s.arg(i).arg(QString(text).replace(u'\n', u"\\n"_s))));
	}
}

void TestMarkdownText::convertsInlineMathToUnicode()
{
	QCOMPARE(markdownForDisplay(u"$\\alpha + \\beta \\leq \\gamma$"_s), u"α + β ≤ γ"_s);
	QCOMPARE(markdownForDisplay(u"\\(E = mc^2\\)"_s), u"E = mc²"_s);
	QCOMPARE(markdownForDisplay(u"$\\sum_{i=1}^{n} x_i$"_s), u"∑ᵢ₌₁ⁿ xᵢ"_s);
	QCOMPARE(markdownForDisplay(u"$\\frac{a+b}{c}$"_s), u"(a+b)/c"_s);
	QCOMPARE(markdownForDisplay(u"$\\sqrt{x^2 + 1}$"_s), u"√(x² + 1)"_s);
	QCOMPARE(markdownForDisplay(u"$x \\in \\mathbb{R}^n$"_s), u"x ∈ ℝⁿ"_s);
	QCOMPARE(markdownForDisplay(u"当$x > 0$时"_s), u"当x > 0时"_s);
	QCOMPARE(markdownForDisplay(u"$a<b$ and $x_{max}$"_s), u"a\\<b and xₘₐₓ"_s);
	QCOMPARE(markdownForDisplay(u"$x_{yz}$"_s), u"x\\_(yz)"_s);
}

void TestMarkdownText::ignoresCurrencyAndCodeForInlineMath()
{
	QCOMPARE(markdownForDisplay(u"$5 and $10"_s), u"$5 and $10"_s);
	QCOMPARE(markdownForDisplay(u"costs $5-$10."_s), u"costs $5-$10."_s);
	QCOMPARE(markdownForDisplay(u"\\$x^2\\$"_s), u"\\$x^2\\$"_s);
	QCOMPARE(markdownForDisplay(u"`$x^2$` and `\\(\\alpha\\)`"_s), u"`$x^2$` and `\\(\\alpha\\)`"_s);
	QCOMPARE(markdownForDisplay(u"```latex\n$\\alpha + \\beta$\n```\n"_s), u"```latex\n$\\alpha + \\beta$\n```\n"_s);
	QCOMPARE(markdownForDisplay(u"Example:\n\n    $\\alpha + \\beta$\n"_s), u"Example:\n\n    $\\alpha + \\beta$\n"_s);
}

void TestMarkdownText::fallsBackGracefullyOnDeepOrLongInlineMath()
{
	const QString deepBraces = QString(128, u'{') + u"x"_s + QString(128, u'}');
	QCOMPARE(markdownForDisplay(u'$' + deepBraces + u'$'), deepBraces);

	const QString deepFrac = u"\\frac{1}{"_s.repeated(80) + u"2"_s + QString(80, u'}');
	QCOMPARE(markdownForDisplay(u'$' + deepFrac + u'$'), deepFrac);

	const QString overlong = u"\\alpha+"_s.repeated(800) + u"\\beta"_s;
	QCOMPARE(markdownForDisplay(u'$' + overlong + u'$'), overlong);
}

void TestMarkdownText::preparesInlineMathWithMarkersAndSkipsCode()
{
	QVERIFY(prepareInlineMath(u"plain text $5 and $10"_s).spans.isEmpty());
	QVERIFY(prepareInlineMath(u"`$x^2$` and `\\(\\alpha\\)`"_s).spans.isEmpty());
	QVERIFY(prepareInlineMath(u"`$x^2$`\n\n```\n\\(\\alpha\\)\n```\n"_s).spans.isEmpty());

	const QString md = u"Let $x^2$ and \\(\\alpha + \\beta\\) and $$a_1$$ with `$ignored$` and $5."_s;
	const PreparedInlineMath prep = prepareInlineMath(md);
	QCOMPARE(prep.spans.size(), 3);
	QCOMPARE(prep.spans.at(0).tex, u"x^2"_s);
	QCOMPARE(prep.spans.at(1).tex, u"\\alpha + \\beta"_s);
	QCOMPARE(prep.spans.at(2).tex, u"a_1"_s);
	QVERIFY(prep.markedMarkdown.contains(prep.spans.at(0).marker));
	QVERIFY(prep.markedMarkdown.contains(prep.spans.at(1).marker));
	QVERIFY(prep.markedMarkdown.contains(prep.spans.at(2).marker));
	QVERIFY(prep.markedMarkdown.contains(u"`$ignored$`"_s));
	QVERIFY(prep.markedMarkdown.contains(u"$5."_s));

	QTextDocument realDoc;
	realDoc.setMarkdown(markdownForDisplay(md));
	QTextDocument probeDoc;
	probeDoc.setMarkdown(prep.markedMarkdown);
	QVERIFY(probeDoc.toPlainText().contains(prep.spans.at(0).marker));
	QVERIFY(!realDoc.toPlainText().contains(QChar(0xE000)));
}

QTEST_MAIN(TestMarkdownText)
#include "tst_markdown_text.moc"
