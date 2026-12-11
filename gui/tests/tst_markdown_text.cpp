#include "session/markdown_text.h"

#include <QFont>
#include <QGuiApplication>
#include <QRandomGenerator>
#include <QTextBlock>
#include <QTextDocument>
#include <QTextFragment>
#include <QtTest>

#include <algorithm>
#include <functional>

using namespace Qt::StringLiterals;
using refgui::session::CjkEmphasisSentinel;
using refgui::session::markdownForDisplay;
using refgui::session::prepareInlineMath;
using refgui::session::PreparedInlineMath;
using refgui::session::stripCjkEmphasisSentinel;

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

namespace
{

void renderMarkdownDocument(QTextDocument& doc, const QString& rawMarkdown)
{
	doc.setMarkdown(markdownForDisplay(rawMarkdown));
	stripCjkEmphasisSentinel(&doc, rawMarkdown);
}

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
		QCOMPARE(markdownForDisplay(approx1), approx1);
		renderMarkdownDocument(doc, approx1);
		QCOMPARE(doc.toPlainText(), approx1);
		QVERIFY(isPlainAt(doc, approx1));

		const QString approx2 = u"（约~5分钟）"_s;
		QCOMPARE(markdownForDisplay(approx2), approx2);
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
		QCOMPARE(markdownForDisplay(raw), raw);
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		const QString raw = u"“\uFE00**(a)**"_s;
		QCOMPARE(markdownForDisplay(raw), raw);
		renderMarkdownDocument(doc, raw);
		QCOMPARE(doc.toPlainText(), raw);
		QVERIFY(isPlainAt(doc, raw));
	}
	{
		const QString raw = u"x \uFE01**(a)**"_s;
		QCOMPARE(markdownForDisplay(raw), raw);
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
		QCOMPARE(markdownForDisplay(emojiRaw), emojiRaw);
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
		QCOMPARE(markdownForDisplay(codeSpan), codeSpan);
		const QString fenced = u"```\n想要**“一”**吗\n```\n"_s;
		QCOMPARE(markdownForDisplay(fenced), fenced);
		const QString indented = u"    想要**“一”**吗\n"_s;
		QCOMPARE(markdownForDisplay(indented), indented);
		const QString escapedDouble = u"想要\\*\\*“一”\\*\\*吗"_s;
		QVERIFY(!markdownForDisplay(escapedDouble).contains(CjkEmphasisSentinel));
		const QString escapedSingle = u"想要\\*“一”\\*吗"_s;
		QVERIFY(!markdownForDisplay(escapedSingle).contains(CjkEmphasisSentinel));
	}
	{
		const QString linkMd = u"[想要**“链接”**吗](https://example.com/a**“b”**c)"_s;
		const QString displayed = markdownForDisplay(linkMd);
		QVERIFY(!displayed.mid(displayed.indexOf(u"]("_s)).contains(CjkEmphasisSentinel));
		renderMarkdownDocument(doc, linkMd);
		QCOMPARE(doc.toPlainText(), u"想要“链接”吗"_s);
		QVERIFY(isBoldAt(doc, u"“链接”"_s));
		QCOMPARE(anchorHrefAt(doc, u"“链接”"_s), u"https://example.com/a**“b”**c"_s);
	}
	{
		const QString bareUrl = u"https://example.com/a**“b”**c"_s;
		QVERIFY(!markdownForDisplay(bareUrl).contains(CjkEmphasisSentinel));
		const QString linkRef = u"[ref]: https://example.com/a**“b”**c"_s;
		QVERIFY(!markdownForDisplay(linkRef).contains(CjkEmphasisSentinel));
		const QString boldQuotedUrl = u"**“https://a.com”**后"_s;
		renderMarkdownDocument(doc, boldQuotedUrl);
		QCOMPARE(doc.toPlainText(), u"“https://a.com”后"_s);
		QVERIFY(isBoldAt(doc, u"“https://a.com”"_s));
		QVERIFY(isPlainAt(doc, u"后"_s));
	}
	{
		const QString withSentinel = u"想要**“一”**\u2CF9吗"_s;
		QCOMPARE(markdownForDisplay(withSentinel), withSentinel);
		renderMarkdownDocument(doc, withSentinel);
		QVERIFY(doc.toPlainText().contains(CjkEmphasisSentinel));
	}
}

QTEST_MAIN(TestMarkdownText)
#include "tst_markdown_text.moc"
