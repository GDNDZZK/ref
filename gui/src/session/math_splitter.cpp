#include "session/math_splitter.h"

#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::session
{
namespace
{

constexpr qsizetype TabWidth = 4;
constexpr qsizetype MaxMathIndent = 3;
// A `$$text` or `\[text` line is held back until its closer; a paragraph that is still open after this many lines is prose.
constexpr qsizetype MaxBufferedMathLines = 64;

QStringView stripTrailingCr(QStringView line)
{
	return line.endsWith(u'\r') ? line.chopped(1) : line;
}

qsizetype indentOf(QStringView line)
{
	qsizetype columns = 0;
	for(const QChar ch : line)
	{
		if(ch == u' ')
		{
			++columns;
		}
		else if(ch == u'\t')
		{
			columns += TabWidth - columns % TabWidth;
		}
		else
		{
			break;
		}
	}
	return columns;
}

qsizetype countLeadingSpace(QStringView line)
{
	qsizetype i = 0;
	while(i < line.size() && (line.at(i) == u' ' || line.at(i) == u'\t'))
	{
		++i;
	}
	return i;
}

// True when the character at `pos` is preceded by an even number of backslashes.
bool isUnescaped(QStringView text, qsizetype pos)
{
	qsizetype backslashes = 0;
	while(pos > backslashes && text.at(pos - 1 - backslashes) == u'\\')
	{
		++backslashes;
	}
	return (backslashes % 2) == 0;
}

qsizetype findClosingPair(QStringView text, QStringView pair)
{
	qsizetype pos = 0;
	while(pos <= text.size() - pair.size())
	{
		const qsizetype found = text.indexOf(pair, pos);
		if(found < 0)
		{
			return -1;
		}
		if(isUnescaped(text, found))
		{
			return found;
		}
		pos = found + 1;
	}
	return -1;
}

} // namespace

QList<MathSplitter::Event> MathSplitter::feed(QStringView delta)
{
	QList<Event> events;
	qsizetype pos = 0;
	while(true)
	{
		const qsizetype lineBreak = delta.indexOf(u'\n', pos);
		if(lineBreak < 0)
		{
			appendToLine(delta.sliced(pos), events);
			return events;
		}
		appendToLine(delta.sliced(pos, lineBreak - pos), events);
		endLine(events, false);
		pos = lineBreak + 1;
	}
}

QList<MathSplitter::Event> MathSplitter::finish()
{
	QList<Event> events;
	endLine(events, true);
	return events;
}

void MathSplitter::appendToLine(QStringView text, QList<Event>& events)
{
	if(m_openDelimiter)
	{
		m_heldLine.append(text);
		return;
	}
	if(m_lineReleased)
	{
		appendProseText(text, events);
		return;
	}
	m_heldLine.append(text);
	if(mayBecomeMathOpener(m_heldLine))
	{
		return;
	}
	m_lineReleased = true;
	appendProseText(std::exchange(m_heldLine, {}), events);
}

void MathSplitter::endLine(QList<Event>& events, bool endOfInput)
{
	if(m_openDelimiter)
	{
		const QString line = std::exchange(m_heldLine, {});
		const QStringView clean = stripTrailingCr(line);
		const QStringView trimmed = clean.trimmed();
		const QStringView closeToken = *m_openDelimiter == Delimiter::Dollar ? QStringView(u"$$") : QStringView(u"\\]");
		const bool isClosingToken = trimmed == closeToken;
		const bool endsWithClosingToken = !isClosingToken && trimmed.endsWith(closeToken) && isUnescaped(trimmed, trimmed.size() - closeToken.size());

		if(m_buffered)
		{
			m_bufferedProse.append(line);
			if(!endOfInput)
			{
				m_bufferedProse.append(u'\n');
			}
			if(isClosingToken || endsWithClosingToken)
			{
				events.append(MathOpened{});
				for(const QString& mathLine : m_bufferedMathLines)
				{
					emitMathLine(mathLine, events);
				}
				if(endsWithClosingToken)
				{
					const QStringView body = trimmed.chopped(closeToken.size()).trimmed();
					if(!body.isEmpty())
					{
						emitMathLine(body, events);
					}
				}
				closeMath(events);
				return;
			}
			const bool paragraphBreak = trimmed.isEmpty();
			const bool overLineCap = m_bufferedMathLines.size() >= MaxBufferedMathLines;
			if(endOfInput || paragraphBreak || overLineCap)
			{
				abandonBufferedMath(events);
				return;
			}
			m_bufferedMathLines.append(clean.toString());
			return;
		}

		if(isClosingToken)
		{
			closeMath(events);
			return;
		}
		if(endsWithClosingToken)
		{
			const QStringView body = trimmed.chopped(closeToken.size()).trimmed();
			if(!body.isEmpty())
			{
				emitMathLine(body, events);
			}
			closeMath(events);
			return;
		}
		emitMathLine(clean, events);
		if(endOfInput)
		{
			closeMath(events);
		}
		return;
	}

	if(std::exchange(m_lineReleased, false))
	{
		m_heldLine.clear();
		if(!endOfInput)
		{
			appendProseText(QStringView(u"\n"), events);
		}
		return;
	}

	const QString line = std::exchange(m_heldLine, {});
	const QStringView clean = stripTrailingCr(line);
	if(indentOf(clean) <= MaxMathIndent)
	{
		const QStringView trimmed = clean.trimmed();
		if(trimmed == "$$"_L1)
		{
			if(!endOfInput)
			{
				m_openDelimiter = Delimiter::Dollar;
				m_mathHasContent = false;
				m_mathPendingBreaks = 0;
				events.append(MathOpened{});
				return;
			}
		}
		else if(trimmed.startsWith("$$"_L1))
		{
			const QStringView rest = trimmed.sliced(2);
			const qsizetype closePos = findClosingPair(rest, QStringView(u"$$"));
			if(closePos >= 0)
			{
				if(rest.sliced(closePos + 2).trimmed().isEmpty())
				{
					const QStringView body = rest.first(closePos).trimmed();
					if(!body.isEmpty())
					{
						events.append(MathOpened{});
						events.append(TextAppended{body.toString()});
						events.append(MathClosed{});
						return;
					}
				}
			}
			else if(!endOfInput)
			{
				m_openDelimiter = Delimiter::Dollar;
				m_mathHasContent = false;
				m_mathPendingBreaks = 0;
				m_buffered = true;
				m_bufferedProse = line + u'\n';
				m_bufferedMathLines.clear();
				const QStringView firstBody = rest.trimmed();
				if(!firstBody.isEmpty())
				{
					m_bufferedMathLines.append(firstBody.toString());
				}
				return;
			}
		}
		else if(trimmed == "\\["_L1)
		{
			if(!endOfInput)
			{
				m_openDelimiter = Delimiter::Bracket;
				m_mathHasContent = false;
				m_mathPendingBreaks = 0;
				events.append(MathOpened{});
				return;
			}
		}
		else if(trimmed.startsWith("\\["_L1))
		{
			const QStringView rest = trimmed.sliced(2);
			const qsizetype closePos = findClosingPair(rest, QStringView(u"\\]"));
			if(closePos >= 0)
			{
				if(rest.sliced(closePos + 2).trimmed().isEmpty())
				{
					const QStringView body = rest.first(closePos).trimmed();
					if(!body.isEmpty())
					{
						events.append(MathOpened{});
						events.append(TextAppended{body.toString()});
						events.append(MathClosed{});
						return;
					}
				}
			}
			else if(!endOfInput)
			{
				m_openDelimiter = Delimiter::Bracket;
				m_mathHasContent = false;
				m_mathPendingBreaks = 0;
				m_buffered = true;
				m_bufferedProse = line + u'\n';
				m_bufferedMathLines.clear();
				const QStringView firstBody = rest.trimmed();
				if(!firstBody.isEmpty())
				{
					m_bufferedMathLines.append(firstBody.toString());
				}
				return;
			}
		}
	}

	if(!line.isEmpty())
	{
		appendProseText(line, events);
	}
	if(!endOfInput)
	{
		appendProseText(QStringView(u"\n"), events);
	}
}

void MathSplitter::emitMathLine(QStringView line, QList<Event>& events)
{
	if(line.trimmed().isEmpty())
	{
		if(m_mathHasContent)
		{
			++m_mathPendingBreaks;
		}
		return;
	}
	QString out;
	if(m_mathHasContent)
	{
		out = QString(1 + m_mathPendingBreaks, u'\n');
	}
	out.append(line);
	m_mathHasContent = true;
	m_mathPendingBreaks = 0;
	events.append(TextAppended{std::move(out)});
}

void MathSplitter::closeMath(QList<Event>& events)
{
	m_openDelimiter.reset();
	m_mathHasContent = false;
	m_mathPendingBreaks = 0;
	m_buffered = false;
	m_bufferedProse.clear();
	m_bufferedMathLines.clear();
	events.append(MathClosed{});
}

// Gives the lines held back for an opener that never closed to the prose, as they were written.
void MathSplitter::abandonBufferedMath(QList<Event>& events)
{
	appendProseText(m_bufferedProse, events);
	m_openDelimiter.reset();
	m_mathHasContent = false;
	m_mathPendingBreaks = 0;
	m_buffered = false;
	m_bufferedProse.clear();
	m_bufferedMathLines.clear();
}

void MathSplitter::appendProseText(QStringView text, QList<Event>& events)
{
	if(text.isEmpty())
	{
		return;
	}
	TextAppended* previous = events.isEmpty() ? nullptr : std::get_if<TextAppended>(&events.back());
	if(previous)
	{
		previous->text.append(text);
		return;
	}
	events.append(TextAppended{text.toString()});
}

bool MathSplitter::mayBecomeMathOpener(QStringView partialLine)
{
	const QStringView clean = stripTrailingCr(partialLine);
	if(indentOf(clean) > MaxMathIndent)
	{
		return false;
	}
	const QStringView rest = clean.sliced(countLeadingSpace(clean));
	if(rest.isEmpty() || rest == "$"_L1 || rest == "\\"_L1)
	{
		return true;
	}
	return rest.startsWith("$$"_L1) || rest.startsWith("\\["_L1);
}

} // namespace refgui::session
