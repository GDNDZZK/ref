#pragma once

#include <QString>
#include <QStringView>
#include <optional>

// Shared lexical normalization for validation only. Never serialize this copy back to the editor.
namespace refgui::proto::jsonc
{

inline bool isJsonSpace(QChar ch)
{
	return ch == u' ' || ch == u'\t' || ch == u'\r' || ch == u'\n';
}

inline bool advanceBlockComment(QStringView text, qsizetype& index, QString& out)
{
	while(index < text.size())
	{
		if(text[index] == u'*' && index + 1 < text.size() && text[index + 1] == u'/')
		{
			++index;
			return true;
		}
		if(text[index] == u'\n')
		{
			out.append(u'\n');
		}
		++index;
	}
	return false;
}

inline std::optional<QString> stripJsoncComments(QStringView text)
{
	if(text.startsWith(u'\uFEFF'))
	{
		text = text.sliced(1);
	}
	QString out;
	out.reserve(text.size());
	bool inString = false;
	bool escaped = false;

	for(qsizetype i = 0; i < text.size(); ++i)
	{
		const QChar ch = text[i];
		if(inString)
		{
			out.append(ch);
			if(escaped)
			{
				escaped = false;
			}
			else if(ch == u'\\')
			{
				escaped = true;
			}
			else if(ch == u'"')
			{
				inString = false;
			}
			continue;
		}

		if(ch == u'"')
		{
			inString = true;
			out.append(ch);
			continue;
		}

		const bool lineComment = ch == u'/' && i + 1 < text.size() && text[i + 1] == u'/';
		if(lineComment)
		{
			i += 2;
			while(i < text.size() && text[i] != u'\n')
			{
				++i;
			}
			if(i < text.size())
			{
				out.append(u'\n');
			}
			continue;
		}

		const bool blockComment = ch == u'/' && i + 1 < text.size() && text[i + 1] == u'*';
		if(blockComment)
		{
			out.append(u' '); // A comment separates tokens; 1/**/2 is not 12.
			i += 2;
			if(!advanceBlockComment(text, i, out))
			{
				return std::nullopt;
			}
			continue;
		}

		out.append(ch);
	}
	return out;
}

inline bool canPrecedeTrailingComma(QChar prev)
{
	return prev != u'\0' && prev != u'{' && prev != u'[' && prev != u',' && prev != u':';
}

inline QString stripTrailingCommas(QStringView text)
{
	QString out;
	out.reserve(text.size());
	bool inString = false;
	bool escaped = false;
	QChar lastTokenChar = u'\0';

	for(qsizetype i = 0; i < text.size(); ++i)
	{
		const QChar ch = text[i];
		if(inString)
		{
			out.append(ch);
			if(escaped)
			{
				escaped = false;
			}
			else if(ch == u'\\')
			{
				escaped = true;
			}
			else if(ch == u'"')
			{
				inString = false;
				lastTokenChar = u'"';
			}
			continue;
		}

		if(ch == u'"')
		{
			inString = true;
			out.append(ch);
			continue;
		}

		if(ch == u',' && canPrecedeTrailingComma(lastTokenChar))
		{
			qsizetype lookahead = i + 1;
			while(lookahead < text.size() && isJsonSpace(text[lookahead]))
			{
				++lookahead;
			}
			const bool beforeClose = lookahead < text.size() && (text[lookahead] == u'}' || text[lookahead] == u']');
			if(beforeClose)
			{
				continue;
			}
		}

		if(!isJsonSpace(ch))
		{
			lastTokenChar = ch;
		}
		out.append(ch);
	}
	return out;
}

} // namespace refgui::proto::jsonc
