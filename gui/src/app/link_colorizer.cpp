#include "link_colorizer.h"

#include <QRegularExpression>
#include <QScopedValueRollback>
#include <QTextBlock>
#include <QTextCharFormat>
#include <QTextDocument>
#include <QTextFragment>
#include <QTimer>
#include <QVariantMap>

#include <algorithm>
using namespace Qt::StringLiterals;

LinkHighlighter::LinkHighlighter(QTextDocument* document, const QColor& color, bool streaming)
	: QSyntaxHighlighter(document)
	, m_color(color)
	, m_streaming(streaming)
{
	m_timer.setSingleShot(true);
	connect(&m_timer, &QTimer::timeout, this, &LinkHighlighter::runRehighlight);
	// setMarkdown() reports only the clear before the import, so the highlighter's own pass sees an
	// empty document. One full pass after the change is done covers the imported text.
	connect(document, &QTextDocument::contentsChanged, this, &LinkHighlighter::scheduleRehighlight);
}

LinkHighlighter::~LinkHighlighter()
{
	m_timer.stop();
	if(QTextDocument* doc = document())
	{
		disconnect(doc, &QTextDocument::contentsChanged, this, &LinkHighlighter::scheduleRehighlight);
	}
	setDocument(nullptr);
}

void LinkHighlighter::scheduleRehighlight()
{
	if(m_highlighting || m_timer.isActive())
	{
		return;
	}
	m_timer.start(m_streaming ? StreamingThrottleMs : 0);
}

void LinkHighlighter::runRehighlight()
{
	if(m_highlighting)
	{
		return;
	}
	const QScopedValueRollback guard(m_highlighting, true); // the new formats report a change too
	rehighlight();
}

void LinkHighlighter::setColor(const QColor& color)
{
	if(color == m_color)
	{
		return;
	}
	m_color = color;
	m_timer.stop();
	runRehighlight();
}

void LinkHighlighter::setStreaming(bool streaming)
{
	if(streaming == m_streaming)
	{
		return;
	}
	m_streaming = streaming;
	if(!m_streaming)
	{
		m_timer.stop();
		runRehighlight();
	}
}

void LinkHighlighter::setHighlightImageTokens(bool enabled)
{
	if(enabled == m_highlightImageTokens)
	{
		return;
	}
	m_highlightImageTokens = enabled;
	m_timer.stop();
	runRehighlight();
}

void LinkHighlighter::setCommandSpans(QList<QPair<int, int>> spans)
{
	if(spans == m_commandSpans)
	{
		return;
	}
	m_commandSpans = std::move(spans);
	m_timer.stop();
	runRehighlight();
}

void LinkHighlighter::highlightBlock(const QString& text)
{
	const QTextBlock current = currentBlock();
	QTextCharFormat format;
	format.setForeground(m_color);
	for(auto it = current.begin(); !it.atEnd(); ++it)
	{
		const QTextFragment fragment = it.fragment();
		if(fragment.charFormat().isAnchor())
		{
			setFormat(fragment.position() - current.position(), fragment.length(), format);
		}
	}
	if(!m_color.isValid())
	{
		return;
	}
	QTextCharFormat tokenFormat;
	tokenFormat.setForeground(m_color);
	if(m_highlightImageTokens)
	{
		static const QRegularExpression imageTokenPattern(u"\\[Image \\d+\\]"_s);
		for(const QRegularExpressionMatch& match : imageTokenPattern.globalMatch(text))
		{
			setFormat(static_cast<int>(match.capturedStart()), static_cast<int>(match.capturedLength()), tokenFormat);
		}
	}
	if(!m_commandSpans.isEmpty())
	{
		const int blockStart = current.position();
		const int blockEnd = blockStart + static_cast<int>(text.size());
		for(const auto& [spanStart, spanEnd] : m_commandSpans)
		{
			if(spanEnd <= blockStart)
			{
				continue;
			}
			if(spanStart >= blockEnd)
			{
				break;
			}
			const int localStart = std::max(spanStart, blockStart) - blockStart;
			const int localEnd = std::min(spanEnd, blockEnd) - blockStart;
			if(localEnd > localStart)
			{
				setFormat(localStart, localEnd - localStart, tokenFormat);
			}
		}
	}
}
LinkColorizer::LinkColorizer(QObject* parent) : QObject(parent)
{
}

void LinkColorizer::setDocument(QQuickTextDocument* document)
{
	if(m_document == document)
	{
		return;
	}
	delete m_highlighter;
	m_document = document;
	if(m_document)
	{
		m_highlighter = new LinkHighlighter(m_document->textDocument(), m_color, m_streaming);
		if(m_highlightImageTokens)
		{
			m_highlighter->setHighlightImageTokens(true);
		}
		if(!m_commandSpans.isEmpty())
		{
			m_highlighter->setCommandSpans(m_commandSpans);
		}
	}
	emit documentChanged();
}

void LinkColorizer::setColor(const QColor& color)
{
	if(m_color == color)
	{
		return;
	}
	m_color = color;
	if(m_highlighter)
	{
		m_highlighter->setColor(color);
	}
	emit colorChanged();
}

void LinkColorizer::setStreaming(bool streaming)
{
	if(m_streaming == streaming)
	{
		return;
	}
	m_streaming = streaming;
	if(m_highlighter)
	{
		m_highlighter->setStreaming(streaming);
	}
	emit streamingChanged();
}

void LinkColorizer::setHighlightImageTokens(bool enabled)
{
	if(m_highlightImageTokens == enabled)
	{
		return;
	}
	m_highlightImageTokens = enabled;
	if(m_highlighter)
	{
		m_highlighter->setHighlightImageTokens(enabled);
	}
	emit highlightImageTokensChanged();
}

void LinkColorizer::setCommandSpans(const QVariantList& spans)
{
	if(m_rawCommandSpans == spans)
	{
		return;
	}
	QList<QPair<int, int>> parsed;
	parsed.reserve(spans.size());
	for(const QVariant& item : spans)
	{
		const QVariantMap map = item.toMap();
		const int start = map.value(u"start"_s, -1).toInt();
		const int end = map.value(u"end"_s, -1).toInt();
		if(start >= 0 && end > start)
		{
			parsed.append({start, end});
		}
	}
	std::ranges::sort(parsed, [](const auto& a, const auto& b) {
		return a.first != b.first ? a.first < b.first : a.second < b.second;
	});
	m_rawCommandSpans = spans;
	m_commandSpans = std::move(parsed);
	if(m_highlighter)
	{
		m_highlighter->setCommandSpans(m_commandSpans);
	}
	emit commandSpansChanged();
}
