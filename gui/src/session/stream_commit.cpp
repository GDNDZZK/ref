#include "session/stream_commit.h"

#include <QChar>
#include <QString>

#include <optional>

using namespace Qt::StringLiterals;

namespace refgui::session
{

namespace
{

constexpr qsizetype MaxBlockIndent = 3;
constexpr qsizetype MinFenceLength = 3;
constexpr qsizetype MaxOrderedDigits = 9;

struct Fence
{
	QChar marker{};
	qsizetype length = 0;
};

enum class MathDelimiter
{
	Dollar,
	Bracket,
};

QStringView stripTrailingCr(QStringView line)
{
	if(!line.isEmpty() && line.back() == u'\r')
	{
		return line.chopped(1);
	}
	return line;
}

qsizetype leadingSpaces(QStringView line)
{
	qsizetype count = 0;
	while(count < line.size() && line.at(count) == u' ')
	{
		++count;
	}
	return count;
}

bool isBlankLine(QStringView line)
{
	for(const QChar ch : line)
	{
		if(ch != u' ' && ch != u'\t' && ch != u'\r')
		{
			return false;
		}
	}
	return true;
}

bool isUnescaped(QStringView line, qsizetype pos)
{
	qsizetype backslashes = 0;
	while(pos > backslashes && line.at(pos - 1 - backslashes) == u'\\')
	{
		++backslashes;
	}
	return (backslashes % 2) == 0;
}

std::optional<Fence> parseOpeningFence(QStringView line)
{
	const qsizetype indent = leadingSpaces(line);
	if(indent > MaxBlockIndent || indent >= line.size())
	{
		return std::nullopt;
	}
	const QChar marker = line.at(indent);
	if(marker != u'`' && marker != u'~')
	{
		return std::nullopt;
	}
	qsizetype length = 0;
	while(indent + length < line.size() && line.at(indent + length) == marker)
	{
		++length;
	}
	if(length < MinFenceLength)
	{
		return std::nullopt;
	}
	if(marker == u'`' && line.sliced(indent + length).contains(u'`'))
	{
		return std::nullopt;
	}
	return Fence{marker, length};
}

bool isClosingFence(QStringView line, const Fence& fence)
{
	const qsizetype indent = leadingSpaces(line);
	if(indent > MaxBlockIndent || indent >= line.size())
	{
		return false;
	}
	qsizetype length = 0;
	while(indent + length < line.size() && line.at(indent + length) == fence.marker)
	{
		++length;
	}
	if(length < fence.length)
	{
		return false;
	}
	return isBlankLine(line.sliced(indent + length));
}

bool hasClosingDollarAfter(QStringView line, qsizetype start)
{
	for(qsizetype i = start; i + 1 < line.size(); ++i)
	{
		if(line.at(i) == u'$' && line.at(i + 1) == u'$' && isUnescaped(line, i))
		{
			return true;
		}
	}
	return false;
}

bool hasClosingBracketAfter(QStringView line, qsizetype start)
{
	for(qsizetype i = start; i + 1 < line.size(); ++i)
	{
		if(line.at(i) == u'\\' && line.at(i + 1) == u']' && isUnescaped(line, i))
		{
			return true;
		}
	}
	return false;
}

std::optional<MathDelimiter> parseOpeningMath(QStringView line)
{
	const qsizetype indent = leadingSpaces(line);
	if(indent > MaxBlockIndent || indent + 2 > line.size())
	{
		return std::nullopt;
	}
	const QStringView body = line.sliced(indent);
	if(body.startsWith(u"$$"_s))
	{
		return hasClosingDollarAfter(body, 2) ? std::nullopt : std::optional<MathDelimiter>{MathDelimiter::Dollar};
	}
	if(body.startsWith(u"\\["_s))
	{
		return hasClosingBracketAfter(body, 2) ? std::nullopt : std::optional<MathDelimiter>{MathDelimiter::Bracket};
	}
	return std::nullopt;
}

bool isClosingMath(QStringView line, MathDelimiter delim)
{
	QStringView trimmed = line;
	while(!trimmed.isEmpty() && (trimmed.back() == u' ' || trimmed.back() == u'\t' || trimmed.back() == u'\r'))
	{
		trimmed = trimmed.chopped(1);
	}
	if(trimmed.size() < 2)
	{
		return false;
	}
	const qsizetype pos = trimmed.size() - 2;
	if(delim == MathDelimiter::Dollar)
	{
		return trimmed.at(pos) == u'$' && trimmed.at(pos + 1) == u'$' && isUnescaped(trimmed, pos);
	}
	return trimmed.at(pos) == u'\\' && trimmed.at(pos + 1) == u']' && isUnescaped(trimmed, pos);
}

bool isListItemStart(QStringView line)
{
	const qsizetype indent = leadingSpaces(line);
	if(indent > MaxBlockIndent || indent >= line.size())
	{
		return false;
	}
	const QChar ch = line.at(indent);
	if(ch == u'-' || ch == u'*' || ch == u'+')
	{
		const qsizetype after = indent + 1;
		return after == line.size() || line.at(after) == u' ' || line.at(after) == u'\t';
	}
	qsizetype digits = 0;
	while(indent + digits < line.size() && digits <= MaxOrderedDigits)
	{
		const QChar d = line.at(indent + digits);
		if(d < u'0' || d > u'9')
		{
			break;
		}
		++digits;
	}
	if(digits == 0 || digits > MaxOrderedDigits || indent + digits >= line.size())
	{
		return false;
	}
	const QChar delim = line.at(indent + digits);
	if(delim != u'.' && delim != u')')
	{
		return false;
	}
	const qsizetype after = indent + digits + 1;
	return after == line.size() || line.at(after) == u' ' || line.at(after) == u'\t';
}

bool isBlockquoteStart(QStringView line)
{
	const qsizetype indent = leadingSpaces(line);
	return indent <= MaxBlockIndent && indent < line.size() && line.at(indent) == u'>';
}

bool lineHasLinkRefDef(QStringView line)
{
	qsizetype pos = 0;
	while(pos < line.size())
	{
		const qsizetype open = line.indexOf(u'[', pos);
		if(open < 0)
		{
			return false;
		}
		const qsizetype close = line.indexOf(u']', open + 1);
		if(close < 0)
		{
			return false;
		}
		if(close > open + 1 && close + 1 < line.size() && line.at(close + 1) == u':')
		{
			return true;
		}
		pos = open + 1;
	}
	return false;
}

} // namespace

qsizetype findSafeCommitOffset(QStringView markdown)
{
	std::optional<Fence> fence;
	std::optional<MathDelimiter> math;
	bool hadBlankLine = false;
	bool inList = false;
	bool lastNonBlankWasQuote = false;
	qsizetype safeOffset = 0;

	qsizetype lineStart = 0;
	while(lineStart < markdown.size())
	{
		const qsizetype nlPos = markdown.indexOf(u'\n', lineStart);
		const qsizetype lineEnd = nlPos < 0 ? markdown.size() : nlPos;
		const QStringView line = stripTrailingCr(markdown.sliced(lineStart, lineEnd - lineStart));
		const qsizetype nextLineStart = nlPos < 0 ? markdown.size() : nlPos + 1;

		if(fence)
		{
			if(isClosingFence(line, *fence))
			{
				fence.reset();
			}
			hadBlankLine = false;
			lineStart = nextLineStart;
			continue;
		}

		if(math)
		{
			if(isClosingMath(line, *math))
			{
				math.reset();
			}
			hadBlankLine = false;
			lineStart = nextLineStart;
			continue;
		}

		if(isBlankLine(line))
		{
			hadBlankLine = true;
			lineStart = nextLineStart;
			continue;
		}

		const bool startsWithTab = !line.isEmpty() && line.at(0) == u'\t';
		const qsizetype indent = leadingSpaces(line);
		const bool invalidIndent = startsWithTab || indent > MaxBlockIndent;
		const bool isList = isListItemStart(line);
		const bool isQuote = isBlockquoteStart(line);

		if(hadBlankLine && !invalidIndent)
		{
			const bool listBlocked = inList && (indent != 0 || isList);
			const bool quoteBlocked = lastNonBlankWasQuote && isQuote;
			if(!listBlocked && !quoteBlocked)
			{
				safeOffset = lineStart;
			}
		}

		if(const std::optional<Fence> openingFence = parseOpeningFence(line))
		{
			fence = openingFence;
			if(indent == 0)
			{
				inList = false;
			}
			lastNonBlankWasQuote = false;
		}
		else if(const std::optional<MathDelimiter> openingMath = parseOpeningMath(line))
		{
			math = openingMath;
			if(indent == 0)
			{
				inList = false;
			}
			lastNonBlankWasQuote = false;
		}
		else
		{
			if(isList)
			{
				inList = true;
			}
			else if(hadBlankLine && indent == 0 && !startsWithTab)
			{
				inList = false;
			}
			lastNonBlankWasQuote = isQuote;
		}

		hadBlankLine = false;
		lineStart = nextLineStart;
	}

	return safeOffset;
}

bool hasLinkReferenceDefinition(QStringView markdown)
{
	std::optional<Fence> fence;
	qsizetype lineStart = 0;
	while(lineStart < markdown.size())
	{
		const qsizetype nlPos = markdown.indexOf(u'\n', lineStart);
		const qsizetype lineEnd = nlPos < 0 ? markdown.size() : nlPos;
		const QStringView line = stripTrailingCr(markdown.sliced(lineStart, lineEnd - lineStart));
		const qsizetype nextLineStart = nlPos < 0 ? markdown.size() : nlPos + 1;

		if(fence)
		{
			if(isClosingFence(line, *fence))
			{
				fence.reset();
			}
			lineStart = nextLineStart;
			continue;
		}

		if(const std::optional<Fence> openingFence = parseOpeningFence(line))
		{
			fence = openingFence;
			lineStart = nextLineStart;
			continue;
		}

		if(lineHasLinkRefDef(line))
		{
			return true;
		}
		lineStart = nextLineStart;
	}
	return false;
}

} // namespace refgui::session
