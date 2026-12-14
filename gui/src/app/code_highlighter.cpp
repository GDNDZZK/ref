#include "code_highlighter.h"

#include <KSyntaxHighlighting/AbstractHighlighter>
#include <KSyntaxHighlighting/Definition>
#include <KSyntaxHighlighting/Format>
#include <KSyntaxHighlighting/Repository>
#include <KSyntaxHighlighting/State>
#include <KSyntaxHighlighting/Theme>

#include <QStringView>
#include <QtAssert>

using namespace Qt::StringLiterals;

namespace refgui::app
{

namespace
{

const QString BreezeDarkTheme = u"Breeze Dark"_s;
const QString BreezeLightTheme = u"Breeze Light"_s;

KSyntaxHighlighting::Repository& repository()
{
	static KSyntaxHighlighting::Repository repo;
	return repo;
}

bool exceedsMaxHighlightChars(const QStringList& lines)
{
	qsizetype totalChars = 0;
	for(const QString& line : lines)
	{
		totalChars += line.size() + 1;
		if(totalChars > MaxHighlightChars)
		{
			return true;
		}
	}
	return false;
}

class SpanCollector final : public KSyntaxHighlighting::AbstractHighlighter
{
public:
	SpanCollector(const KSyntaxHighlighting::Definition& def, const KSyntaxHighlighting::Theme& activeTheme)
	{
		setDefinition(def);
		setTheme(activeTheme);
	}

	KSyntaxHighlighting::State highlight(
		QStringView line,
		const KSyntaxHighlighting::State& state,
		HighlightedLine* spans)
	{
		m_spans = spans;
		const KSyntaxHighlighting::State nextState = highlightLine(line, state);
		m_spans = nullptr;
		return nextState;
	}

protected:
	void applyFormat(int offset, int length, const KSyntaxHighlighting::Format& format) override
	{
		if(m_spans == nullptr || length <= 0)
		{
			return;
		}

		const KSyntaxHighlighting::Theme activeTheme = theme();
		const bool hasColor = format.hasTextColor(activeTheme);
		const bool bold = format.isBold(activeTheme);
		const bool italic = format.isItalic(activeTheme);
		const bool underline = format.isUnderline(activeTheme);
		const bool strike = format.isStrikeThrough(activeTheme);
		if(!hasColor && !bold && !italic && !underline && !strike)
		{
			return;
		}

		HighlightSpan span;
		span.start = offset;
		span.length = length;
		if(hasColor)
		{
			// Leave foreground invalid when Breeze leaves a style at Normal color (e.g. Keyword).
			span.foreground = format.textColor(activeTheme);
		}
		span.bold = bold;
		span.italic = italic;
		span.underline = underline;
		span.strikeThrough = strike;
		m_spans->append(span);
	}

private:
	HighlightedLine* m_spans = nullptr;
};

} // namespace

QList<HighlightedLine> highlightSourceLines(
	const QString& filePath,
	const QStringList& lines,
	const QList<bool>& resetBefore,
	bool dark)
{
	Q_ASSERT(resetBefore.size() == lines.size());

	if(exceedsMaxHighlightChars(lines))
	{
		return {};
	}

	const KSyntaxHighlighting::Definition def = repository().definitionForFileName(filePath);
	if(!def.isValid())
	{
		return {};
	}

	const KSyntaxHighlighting::Theme activeTheme = repository().theme(dark ? BreezeDarkTheme : BreezeLightTheme);
	SpanCollector highlighter(def, activeTheme);

	QList<HighlightedLine> result(lines.size());
	KSyntaxHighlighting::State state;
	for(qsizetype i = 0; i < lines.size(); ++i)
	{
		if(resetBefore[i])
		{
			state = KSyntaxHighlighting::State{};
		}
		state = highlighter.highlight(lines[i], state, &result[i]);
	}
	return result;
}

QList<HighlightedLine> highlightDiffLines(
	const QString& filePath,
	const QStringList& lines,
	const QList<DiffSide>& sides,
	bool dark)
{
	Q_ASSERT(sides.size() == lines.size());

	if(exceedsMaxHighlightChars(lines))
	{
		return {};
	}

	const KSyntaxHighlighting::Definition def = repository().definitionForFileName(filePath);
	if(!def.isValid())
	{
		return {};
	}

	const KSyntaxHighlighting::Theme activeTheme = repository().theme(dark ? BreezeDarkTheme : BreezeLightTheme);
	SpanCollector highlighter(def, activeTheme);

	QList<HighlightedLine> result(lines.size());
	KSyntaxHighlighting::State oldState;
	KSyntaxHighlighting::State newState;
	for(qsizetype i = 0; i < lines.size(); ++i)
	{
		switch(sides[i])
		{
		case DiffSide::Header:
			oldState = KSyntaxHighlighting::State{};
			newState = KSyntaxHighlighting::State{};
			break;
		case DiffSide::Old:
			oldState = highlighter.highlight(lines[i], oldState, &result[i]);
			break;
		case DiffSide::New:
			newState = highlighter.highlight(lines[i], newState, &result[i]);
			break;
		case DiffSide::Both:
			oldState = highlighter.highlight(lines[i], oldState, &result[i]);
			newState = highlighter.highlight(lines[i], newState, nullptr);
			break;
		}
	}
	return result;
}

} // namespace refgui::app
