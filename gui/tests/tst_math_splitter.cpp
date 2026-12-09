#include "session/math_splitter.h"

#include <QTest>

using namespace Qt::StringLiterals;
using refgui::session::MathSplitter;

namespace
{

QString render(const QList<MathSplitter::Event>& events)
{
	QString rendered;
	for(const MathSplitter::Event& event : events)
	{
		if(std::holds_alternative<MathSplitter::MathOpened>(event))
		{
			rendered += u"[math]"_s;
		}
		else if(std::holds_alternative<MathSplitter::MathClosed>(event))
		{
			rendered += u"[/math]"_s;
		}
		else
		{
			rendered += std::get<MathSplitter::TextAppended>(event).text;
		}
	}
	return rendered;
}

QString splitWhole(const QString& input)
{
	MathSplitter splitter;
	const QString fed = render(splitter.feed(input));
	return fed + render(splitter.finish());
}

QString splitPerCharacter(const QString& input)
{
	MathSplitter splitter;
	QString rendered;
	for(const QChar c : input)
	{
		rendered += render(splitter.feed(QStringView(&c, 1)));
	}
	return rendered + render(splitter.finish());
}

} // namespace

class TestMathSplitter : public QObject
{
	Q_OBJECT

private slots:
	void splits_data();
	void splits();
	void splitsPerCharacter_data();
	void splitsPerCharacter();

	void releasesProseBeforeLineEnds();
	void holdsPotentialOpener();
};

void TestMathSplitter::splits_data()
{
	QTest::addColumn<QString>("input");
	QTest::addColumn<QString>("expected");

	QTest::newRow("plain") << u"Hello\nworld"_s << u"Hello\nworld"_s;
	QTest::newRow("single line dollar") << u"$$E = mc^2$$"_s << u"[math]E = mc^2[/math]"_s;
	QTest::newRow("multiline dollar") << u"$$\na + b\n$$"_s << u"[math]a + b[/math]"_s;
	QTest::newRow("single line bracket") << u"\\[x^2 + y^2 = z^2\\]"_s << u"[math]x^2 + y^2 = z^2[/math]"_s;
	QTest::newRow("multiline bracket") << u"\\[\n\\frac{a}{b}\n\\]"_s << u"[math]\\frac{a}{b}[/math]"_s;
	QTest::newRow("unclosed multiline dollar at eof") << u"$$\nx = 1"_s << u"[math]x = 1[/math]"_s;

	QTest::newRow("crlf multiline") << u"$$\r\nx = 1\r\n$$\r\n"_s << u"[math]x = 1[/math]"_s;
	QTest::newRow("crlf single line") << u"$$x = 1$$\r\nnext"_s << u"[math]x = 1[/math]next"_s;

	QTest::newRow("unclosed same-line dollar is prose") << u"$$ is shell PID\nnext line"_s << u"$$ is shell PID\nnext line"_s;
	QTest::newRow("unclosed same-line bracket is prose") << u"\\[array index\nnext line"_s << u"\\[array index\nnext line"_s;
	QTest::newRow("trailing text after closing dollar is prose") << u"$$x$$ trailing\nmore"_s << u"$$x$$ trailing\nmore"_s;

	QTest::newRow("three spaces indent is math") << u"   $$x = 1$$"_s << u"[math]x = 1[/math]"_s;
	QTest::newRow("four spaces indent is not math") << u"    $$\nx\n    $$"_s << u"    $$\nx\n    $$"_s;
	QTest::newRow("escaped leading dollar is not math") << u"\\$$x$$"_s << u"\\$$x$$"_s;
	QTest::newRow("escaped inner dollar does not close") << u"$$a \\$$ b$$"_s << u"[math]a \\$$ b[/math]"_s;

	QTest::newRow("blank lines inside math kept") << u"$$\nx\n\ny\n$$"_s << u"[math]x\n\ny[/math]"_s;
	QTest::newRow("adjacent prose and table")
		<< u"Before\n$$\na = 1\n$$\n| col |\n| --- |\n| val |"_s
		<< u"Before\n[math]a = 1[/math]| col |\n| --- |\n| val |"_s;
}

void TestMathSplitter::splits()
{
	QFETCH(QString, input);
	QFETCH(QString, expected);

	QCOMPARE(splitWhole(input), expected);
}

void TestMathSplitter::splitsPerCharacter_data()
{
	splits_data();
}

void TestMathSplitter::splitsPerCharacter()
{
	QFETCH(QString, input);
	QFETCH(QString, expected);

	QCOMPARE(splitPerCharacter(input), expected);
}

void TestMathSplitter::releasesProseBeforeLineEnds()
{
	MathSplitter splitter;

	QCOMPARE(render(splitter.feed(u"Hello wor")), u"Hello wor"_s);
	QCOMPARE(render(splitter.feed(u"ld\nnext")), u"ld\nnext"_s);
}

void TestMathSplitter::holdsPotentialOpener()
{
	MathSplitter splitter;

	QCOMPARE(render(splitter.feed(u"$")), QString());
	QCOMPARE(render(splitter.feed(u"$")), QString());
	QCOMPARE(render(splitter.feed(u"x")), QString());
	QCOMPARE(render(splitter.feed(u"\nnext\n")), u"$$x\nnext\n"_s);

	QCOMPARE(render(splitter.feed(u"$")), QString());
	QCOMPARE(render(splitter.feed(u"$\n")), u"[math]"_s);
	QCOMPARE(render(splitter.feed(u"x\n")), u"x"_s);
	QCOMPARE(render(splitter.feed(u"$$\n")), u"[/math]"_s);
}

QTEST_GUILESS_MAIN(TestMathSplitter)
#include "tst_math_splitter.moc"
