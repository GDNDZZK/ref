#include "app/code_highlighter.h"

#include <KSyntaxHighlighting/Repository>
#include <KSyntaxHighlighting/Theme>

#include <QColor>
#include <QList>
#include <QObject>
#include <QString>
#include <QStringList>
#include <QtTest>

using namespace Qt::StringLiterals;
using namespace refgui::app;

namespace
{

const QString BreezeDarkTheme = u"Breeze Dark"_s;
const QString BreezeLightTheme = u"Breeze Light"_s;

KSyntaxHighlighting::Theme breezeTheme(bool dark)
{
	static KSyntaxHighlighting::Repository repo;
	return repo.theme(dark ? BreezeDarkTheme : BreezeLightTheme);
}

QColor themeColor(bool dark, KSyntaxHighlighting::Theme::TextStyle style)
{
	return QColor::fromRgba(breezeTheme(dark).textColor(style));
}

const HighlightSpan* spanAt(const HighlightedLine& line, int offset)
{
	for(const HighlightSpan& span : line)
	{
		if(offset >= span.start && offset < span.start + span.length)
		{
			return &span;
		}
	}
	return nullptr;
}

} // namespace

class TestCodeHighlighter : public QObject
{
	Q_OBJECT

private slots:
	void sourceKeepsCommentState();
	void resetBeforeBreaksState();
	void diffSidesDoNotLeak();
	void headerResetsBoth();
	void keywordHasBoldWithoutForeground();
	void unknownExtensionIsPlain();
	void oversizedIsPlain();
	void darkAndLightDiffer();
};

void TestCodeHighlighter::sourceKeepsCommentState()
{
	const QStringList lines = {u"/* a"_s, u"b */"_s, u"int x;"_s};
	const QList<bool> resetBefore = {false, false, false};
	const QList<HighlightedLine> result = highlightSourceLines(u"x.cpp"_s, lines, resetBefore, true);

	QCOMPARE(result.size(), static_cast<qsizetype>(3));
	const QColor commentColor = themeColor(true, KSyntaxHighlighting::Theme::Comment);
	const QColor dataTypeColor = themeColor(true, KSyntaxHighlighting::Theme::DataType);

	const HighlightSpan* line0Span = spanAt(result[0], 0);
	QVERIFY(line0Span != nullptr);
	QCOMPARE(line0Span->foreground, commentColor);

	const HighlightSpan* line1Span = spanAt(result[1], 0);
	QVERIFY(line1Span != nullptr);
	QCOMPARE(line1Span->foreground, commentColor);

	const HighlightSpan* intSpan = spanAt(result[2], 0);
	QVERIFY(intSpan != nullptr);
	QCOMPARE(intSpan->foreground, dataTypeColor);
}

void TestCodeHighlighter::resetBeforeBreaksState()
{
	const QStringList lines = {u"/* a"_s, u"int x;"_s};
	const QList<bool> resetBefore = {false, true};
	const QList<HighlightedLine> result = highlightSourceLines(u"x.cpp"_s, lines, resetBefore, true);

	QCOMPARE(result.size(), static_cast<qsizetype>(2));
	const HighlightSpan* line0Span = spanAt(result[0], 0);
	QVERIFY(line0Span != nullptr);
	QCOMPARE(line0Span->foreground, themeColor(true, KSyntaxHighlighting::Theme::Comment));

	const HighlightSpan* intSpan = spanAt(result[1], 0);
	QVERIFY(intSpan != nullptr);
	QCOMPARE(intSpan->foreground, themeColor(true, KSyntaxHighlighting::Theme::DataType));
}

void TestCodeHighlighter::diffSidesDoNotLeak()
{
	const QStringList lines = {u"/* old"_s, u"int x;"_s};
	const QList<DiffSide> sides = {DiffSide::Old, DiffSide::New};
	const QList<HighlightedLine> result = highlightDiffLines(u"x.cpp"_s, lines, sides, true);

	QCOMPARE(result.size(), static_cast<qsizetype>(2));
	const HighlightSpan* oldSpan = spanAt(result[0], 0);
	QVERIFY(oldSpan != nullptr);
	QCOMPARE(oldSpan->foreground, themeColor(true, KSyntaxHighlighting::Theme::Comment));

	const HighlightSpan* newIntSpan = spanAt(result[1], 0);
	QVERIFY(newIntSpan != nullptr);
	QCOMPARE(newIntSpan->foreground, themeColor(true, KSyntaxHighlighting::Theme::DataType));
}

void TestCodeHighlighter::headerResetsBoth()
{
	const QStringList lines = {u"/* a"_s, u"@@ -1 +1 @@"_s, u"int x;"_s};
	const QList<DiffSide> sides = {DiffSide::Both, DiffSide::Header, DiffSide::Both};
	const QList<HighlightedLine> result = highlightDiffLines(u"x.cpp"_s, lines, sides, true);

	QCOMPARE(result.size(), static_cast<qsizetype>(3));
	QVERIFY(result[1].isEmpty());
	const HighlightSpan* intSpan = spanAt(result[2], 0);
	QVERIFY(intSpan != nullptr);
	QCOMPARE(intSpan->foreground, themeColor(true, KSyntaxHighlighting::Theme::DataType));

	const QList<DiffSide> newSides = {DiffSide::Both, DiffSide::Header, DiffSide::New};
	const QList<HighlightedLine> newResult = highlightDiffLines(u"x.cpp"_s, lines, newSides, true);
	QCOMPARE(newResult.size(), static_cast<qsizetype>(3));
	QVERIFY(newResult[1].isEmpty());
	const HighlightSpan* newIntSpan = spanAt(newResult[2], 0);
	QVERIFY(newIntSpan != nullptr);
	QCOMPARE(newIntSpan->foreground, themeColor(true, KSyntaxHighlighting::Theme::DataType));
}

void TestCodeHighlighter::keywordHasBoldWithoutForeground()
{
	const QStringList lines = {u"return 0;"_s};
	const QList<bool> resetBefore = {false};
	const QList<HighlightedLine> result = highlightSourceLines(u"x.cpp"_s, lines, resetBefore, false);

	QCOMPARE(result.size(), static_cast<qsizetype>(1));
	const HighlightSpan* returnSpan = spanAt(result[0], 0);
	QVERIFY(returnSpan != nullptr);
	QVERIFY(returnSpan->bold);
	QVERIFY(!returnSpan->foreground.isValid());
}

void TestCodeHighlighter::unknownExtensionIsPlain()
{
	const QStringList lines = {u"int x = 1;"_s};
	const QList<bool> resetBefore = {false};
	const QList<DiffSide> sides = {DiffSide::Both};

	QVERIFY(highlightSourceLines(u"foo.unknownext"_s, lines, resetBefore, true).isEmpty());
	QVERIFY(highlightDiffLines(u"foo.unknownext"_s, lines, sides, true).isEmpty());
}

void TestCodeHighlighter::oversizedIsPlain()
{
	const QString line = u"int x;"_s + QString(93, u' '); // 99 + 1 = 100 chars per line
	const QStringList atLimit(2000, line);
	const QList<bool> resetAtLimit(atLimit.size(), false);
	const QList<HighlightedLine> atLimitResult = highlightSourceLines(u"x.cpp"_s, atLimit, resetAtLimit, true);
	QCOMPARE(atLimitResult.size(), atLimit.size());
	QVERIFY(spanAt(atLimitResult[0], 0) != nullptr);

	QStringList overLimit = atLimit;
	overLimit.append(QString()); // +1 pushes total Σ(line.size() + 1) to 200'001
	const QList<bool> resetOverLimit(overLimit.size(), false);
	const QList<DiffSide> sidesOverLimit(overLimit.size(), DiffSide::Both);

	QVERIFY(highlightSourceLines(u"x.cpp"_s, overLimit, resetOverLimit, true).isEmpty());
	QVERIFY(highlightDiffLines(u"x.cpp"_s, overLimit, sidesOverLimit, true).isEmpty());
}

void TestCodeHighlighter::darkAndLightDiffer()
{
	const QStringList lines = {u"int x; // c"_s};
	const QList<bool> resetBefore = {false};
	const QList<HighlightedLine> darkResult = highlightSourceLines(u"x.cpp"_s, lines, resetBefore, true);
	const QList<HighlightedLine> lightResult = highlightSourceLines(u"x.cpp"_s, lines, resetBefore, false);

	QCOMPARE(darkResult.size(), static_cast<qsizetype>(1));
	QCOMPARE(lightResult.size(), static_cast<qsizetype>(1));

	const HighlightSpan* darkDataType = spanAt(darkResult[0], 0);
	const HighlightSpan* lightDataType = spanAt(lightResult[0], 0);
	QVERIFY(darkDataType != nullptr && lightDataType != nullptr);
	QVERIFY(darkDataType->foreground.isValid() && lightDataType->foreground.isValid());
	QVERIFY(darkDataType->foreground != lightDataType->foreground);

	const int commentOffset = static_cast<int>(lines[0].indexOf(u"// c"_s));
	const HighlightSpan* darkComment = spanAt(darkResult[0], commentOffset);
	const HighlightSpan* lightComment = spanAt(lightResult[0], commentOffset);
	QVERIFY(darkComment != nullptr && lightComment != nullptr);
	QVERIFY(darkComment->foreground.isValid() && lightComment->foreground.isValid());
	QVERIFY(darkComment->foreground != lightComment->foreground);
}

QTEST_MAIN(TestCodeHighlighter)
#include "tst_code_highlighter.moc"
