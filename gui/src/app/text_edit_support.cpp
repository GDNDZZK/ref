#include "text_edit_support.h"

#include "code_highlighter.h"
#include "proto/config_jsonc.h"

#include <QJsonDocument>
#include <QJsonObject>

#include <algorithm>

namespace
{

constexpr qsizetype MaxFormatDepth = 128;

QStringView detectLineEnding(QStringView text)
{
	const qsizetype crlf = text.indexOf(u"\r\n");
	const qsizetype lf = text.indexOf(u'\n');
	if(crlf >= 0 && (lf < 0 || crlf < lf))
	{
		return u"\r\n";
	}
	return u"\n";
}

QStringView detectTrailingNewline(QStringView text)
{
	if(text.endsWith(u"\r\n"))
	{
		return u"\r\n";
	}
	if(text.endsWith(u'\n'))
	{
		return u"\n";
	}
	return {};
}

} // namespace

int TextEditSupport::maxHighlightChars() const
{
	return static_cast<int>(refgui::app::MaxHighlightChars);
}

QString TextEditSupport::formatConfigForEditing(const QString& rawText) const
{
	using namespace refgui::proto::jsonc;
	const qsizetype limit = refgui::app::MaxHighlightChars;
	if(rawText.size() > limit)
	{
		return rawText;
	}
	const bool hasBom = rawText.startsWith(u'\uFEFF');
	const QStringView body = hasBom ? QStringView(rawText).sliced(1) : QStringView(rawText);
	const QStringView eol = detectLineEnding(body);
	const QStringView trailingNewline = detectTrailingNewline(body);

	QStringView text = body;
	while(!text.isEmpty() && isJsonSpace(text.front()))
	{
		text = text.sliced(1);
	}
	while(!text.isEmpty() && isJsonSpace(text.back()))
	{
		text = text.first(text.size() - 1);
	}
	if(!text.startsWith(u'{') || !text.endsWith(u'}'))
	{
		return rawText;
	}
	// Validation only. In particular, never render Qt's numeric values or decoded strings.
	const auto document = QJsonDocument::fromJson(stripTrailingCommas(text).toUtf8());
	if(!document.isObject() || document.object().isEmpty())
	{
		return rawText;
	}

	const qsizetype suffixLen = trailingNewline.size();
	const qsizetype maxBodyOut = limit - suffixLen;
	QString out;
	out.reserve(std::min(limit, text.size() + (hasBom ? 1 : 0) + suffixLen));
	if(hasBom)
	{
		if(1 > maxBodyOut)
		{
			return rawText;
		}
		out.append(u'\uFEFF');
	}

	qsizetype depth = 0;
	bool quoted = false;
	bool escaped = false;
	QChar previous;
	for(const QChar ch : text)
	{
		if(!quoted)
		{
			if(isJsonSpace(ch))
			{
				continue;
			}
			if(ch == u'/')
			{
				return rawText;
			}
			const bool closing = ch == u'}' || ch == u']';
			const bool opened = previous == u'{' || previous == u'[';
			if(closing)
			{
				--depth;
			}
			if((closing && !opened) || (!closing && (opened || previous == u',')))
			{
				if(depth < 0 || depth > MaxFormatDepth)
				{
					return rawText;
				}
				const qsizetype needed = eol.size() + depth * 2;
				if(out.size() + needed + 1 > maxBodyOut)
				{
					return rawText;
				}
				out.append(eol);
				out.append(QString(depth * 2, u' '));
			}
			else if(previous == u':')
			{
				if(out.size() + 2 > maxBodyOut)
				{
					return rawText;
				}
				out.append(u' ');
			}
			if(ch == u'{' || ch == u'[')
			{
				++depth;
				if(depth > MaxFormatDepth)
				{
					return rawText;
				}
			}
			quoted = ch == u'"';
		}
		else if(escaped)
		{
			escaped = false;
		}
		else if(ch == u'\\')
		{
			escaped = true;
		}
		else if(ch == u'"')
		{
			quoted = false;
		}
		if(out.size() + 1 > maxBodyOut)
		{
			return rawText;
		}
		out.append(ch);
		previous = ch;
	}
	if(depth != 0 || quoted || escaped)
	{
		return rawText;
	}
	if(!trailingNewline.isEmpty())
	{
		if(out.size() + suffixLen > limit)
		{
			return rawText;
		}
		out.append(trailingNewline);
	}
	return out;
}

QString TextEditSupport::mergeConfigEdit(const QString& previousRaw, const QString& nextDisplay) const
{
	const bool hadBom = previousRaw.startsWith(u'\uFEFF');
	const bool nextHasBom = nextDisplay.startsWith(u'\uFEFF');
	const QStringView prev = hadBom ? QStringView(previousRaw).sliced(1) : QStringView(previousRaw);
	const QStringView next = (hadBom && nextHasBom) ? QStringView(nextDisplay).sliced(1) : QStringView(nextDisplay);
	const bool keepBom = hadBom && !nextDisplay.isEmpty();

	if(!prev.contains(u'\r') && !prev.contains(u'\u2029'))
	{
		if(!keepBom)
		{
			return nextDisplay;
		}
		if(nextHasBom)
		{
			return nextDisplay;
		}
		QString out;
		out.reserve(1 + nextDisplay.size());
		out.append(u'\uFEFF');
		out.append(nextDisplay);
		return out;
	}

	qsizetype prevStart = 0;
	qsizetype nextStart = 0;
	while(prevStart < prev.size() && nextStart < next.size())
	{
		const QChar ch = prev[prevStart];
		if(ch == u'\r')
		{
			if(next[nextStart] != u'\n')
			{
				break;
			}
			prevStart += (prevStart + 1 < prev.size() && prev[prevStart + 1] == u'\n') ? 2 : 1;
			++nextStart;
		}
		else if(ch == u'\u2029')
		{
			if(next[nextStart] != u'\n')
			{
				break;
			}
			++prevStart;
			++nextStart;
		}
		else if(ch == next[nextStart])
		{
			++prevStart;
			++nextStart;
		}
		else
		{
			break;
		}
	}
	if(prevStart == prev.size() && nextStart == next.size())
	{
		return previousRaw;
	}

	qsizetype prevEnd = prev.size();
	qsizetype nextEnd = next.size();
	while(prevEnd > prevStart && nextEnd > nextStart)
	{
		const QChar ch = prev[prevEnd - 1];
		if(ch == u'\n')
		{
			if(next[nextEnd - 1] != u'\n')
			{
				break;
			}
			const bool isCrlf = (prevEnd - 1 > prevStart) && prev[prevEnd - 2] == u'\r';
			prevEnd -= isCrlf ? 2 : 1;
			--nextEnd;
		}
		else if(ch == u'\r' || ch == u'\u2029')
		{
			if(next[nextEnd - 1] != u'\n')
			{
				break;
			}
			--prevEnd;
			--nextEnd;
		}
		else if(ch == next[nextEnd - 1])
		{
			--prevEnd;
			--nextEnd;
		}
		else
		{
			break;
		}
	}

	const QStringView eol = detectLineEnding(prev);
	const QStringView rawMiddle = next.sliced(nextStart, nextEnd - nextStart);
	QString middle;
	if(eol == QStringView(u"\r\n") && (rawMiddle.contains(u'\n') || rawMiddle.contains(u'\r')))
	{
		middle.reserve(rawMiddle.size() + 8);
		for(qsizetype i = 0; i < rawMiddle.size(); ++i)
		{
			const QChar ch = rawMiddle[i];
			if(ch == u'\r')
			{
				if(i + 1 < rawMiddle.size() && rawMiddle[i + 1] == u'\n')
				{
					++i;
				}
				middle.append(eol);
			}
			else if(ch == u'\n')
			{
				middle.append(eol);
			}
			else
			{
				middle.append(ch);
			}
		}
	}
	else
	{
		middle = rawMiddle.toString();
	}

	QString out;
	out.reserve((keepBom ? 1 : 0) + prevStart + middle.size() + (prev.size() - prevEnd));
	if(keepBom)
	{
		out.append(u'\uFEFF');
	}
	out.append(prev.first(prevStart));
	out.append(middle);
	out.append(prev.sliced(prevEnd));
	return out;
}
