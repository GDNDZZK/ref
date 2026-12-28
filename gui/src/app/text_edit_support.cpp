#include "text_edit_support.h"

#include "code_highlighter.h"
#include "proto/config_jsonc.h"

#include <QJsonDocument>
#include <QJsonObject>

int TextEditSupport::maxHighlightChars() const
{
	return static_cast<int>(refgui::app::MaxHighlightChars);
}

QString TextEditSupport::indentedConfigPreview(const QString& rawText) const
{
	using namespace refgui::proto::jsonc;
	const auto limit = refgui::app::MaxHighlightChars;
	if(rawText.size() > limit)
	{
		return {};
	}
	QStringView text(rawText);
	while(!text.isEmpty() && isJsonSpace(text.front()))
	{
		text = text.sliced(1);
	}
	while(!text.isEmpty() && isJsonSpace(text.back()))
	{
		text = text.first(text.size() - 1);
	}
	if(!text.startsWith(u'{') || text.contains(u'\n') || text.contains(u'\r'))
	{
		return {};
	}
	// Validation only. In particular, never render Qt's numeric values or decoded strings.
	const auto document = QJsonDocument::fromJson(stripTrailingCommas(text).toUtf8());
	if(!document.isObject() || document.object().isEmpty())
	{
		return {};
	}
	QString out;
	out.reserve(text.size());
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
				return {};
			}
			const bool closing = ch == u'}' || ch == u']';
			const bool opened = previous == u'{' || previous == u'[';
			if(closing)
			{
				--depth;
			}
			if((closing && !opened) || (!closing && (opened || previous == u',')))
			{
				if(depth < 0 || out.size() + 1 + depth * 2 >= limit)
				{
					return {};
				}
				out.append(u'\n');
				out.append(QString(depth * 2, u' '));
			}
			else if(previous == u':')
			{
				if(out.size() + 1 >= limit)
				{
					return {};
				}
				out.append(u' ');
			}
			if(ch == u'{' || ch == u'[')
			{
				++depth;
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
		if(out.size() >= limit)
		{
			return {};
		}
		out.append(ch);
		previous = ch;
	}
	return depth == 0 && !quoted ? out : QString();
}
