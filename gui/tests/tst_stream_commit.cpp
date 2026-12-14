#include "session/stream_commit.h"

#include <QtTest>

using namespace Qt::StringLiterals;
using refgui::session::findSafeCommitOffset;
using refgui::session::hasLinkReferenceDefinition;

class TestStreamCommit : public QObject
{
	Q_OBJECT

private slots:
	void safeCommitOffset_data();
	void safeCommitOffset();
	void linkReferenceDefinition_data();
	void linkReferenceDefinition();
};

void TestStreamCommit::safeCommitOffset_data()
{
	QTest::addColumn<QString>("markdown");
	QTest::addColumn<qsizetype>("expected");

	QTest::newRow("paragraphBreak") << u"a\n\nb"_s << qsizetype{3};
	QTest::newRow("trailingBlankOnly") << u"a\n\n"_s << qsizetype{0};
	QTest::newRow("multipleParagraphs") << u"a\n\nb\n\nc"_s << qsizetype{6};
	QTest::newRow("closedFenceThenBlank") << u"```\nx\n\ny\n```\n\nz"_s << qsizetype{14};
	QTest::newRow("unclosedFence") << u"```\nx\n\ny"_s << qsizetype{0};
	QTest::newRow("shortClosingFence") << u"~~~~\nx\n~~~\n\ny"_s << qsizetype{0};
	QTest::newRow("looseBulletList") << u"- a\n\n- b"_s << qsizetype{0};
	QTest::newRow("listThenCol0Paragraph") << u"- a\n\nb"_s << qsizetype{5};
	QTest::newRow("listIndentedContinuation") << u"- a\n\n  b"_s << qsizetype{0};
	QTest::newRow("listTabContinuation") << u"- a\n\n\tb\n\n- c"_s << qsizetype{0};
	QTest::newRow("listContinuationPersists") << u"- a\n\n  b\n\n  c"_s << qsizetype{0};
	QTest::newRow("looseOrderedListThenCol0") << u"1. a\n\n2. b\n\nc"_s << qsizetype{12};
	QTest::newRow("adjacentBlockquotes") << u"> q\n\n> r"_s << qsizetype{0};
	QTest::newRow("blockquoteThenParagraph") << u"> q\n\nr"_s << qsizetype{5};
	QTest::newRow("indentedCode4Spaces") << u"p\n\n    code"_s << qsizetype{0};
	QTest::newRow("indentedCodeTab") << u"p\n\n\tcode"_s << qsizetype{0};
	QTest::newRow("multipleBlankLines") << u"p\n\n\n\nq"_s << qsizetype{5};
	QTest::newRow("closedMathBlock") << u"$$\na\n\nb\n$$\n\nc"_s << qsizetype{12};
	QTest::newRow("unclosedDollarMathBlock") << u"$$\na\n\nb"_s << qsizetype{0};
	QTest::newRow("unclosedBracketMathBlock") << u"\\[\na\n\nb"_s << qsizetype{0};
	QTest::newRow("singleLineMathThenBlank") << u"$$x$$\n\ny"_s << qsizetype{7};
	QTest::newRow("crlfLineEndings") << u"p\r\n\r\nq"_s << qsizetype{5};
}

void TestStreamCommit::safeCommitOffset()
{
	QFETCH(QString, markdown);
	QFETCH(qsizetype, expected);

	QCOMPARE(findSafeCommitOffset(markdown), expected);
}

void TestStreamCommit::linkReferenceDefinition_data()
{
	QTest::addColumn<QString>("markdown");
	QTest::addColumn<bool>("expected");

	QTest::newRow("topLevelDef") << u"[a]: http://x"_s << true;
	QTest::newRow("listItemDef") << u"- [a]: x"_s << true;
	QTest::newRow("insideFencedCode") << u"```\n[a]: x\n```"_s << false;
	QTest::newRow("referenceUseOnly") << u"see [a] and [b]"_s << false;
}

void TestStreamCommit::linkReferenceDefinition()
{
	QFETCH(QString, markdown);
	QFETCH(bool, expected);

	QCOMPARE(hasLinkReferenceDefinition(markdown), expected);
}

QTEST_MAIN(TestStreamCommit)
#include "tst_stream_commit.moc"
