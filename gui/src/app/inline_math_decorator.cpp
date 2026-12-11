#include "inline_math_decorator.h"

#include "math/math_image_provider.h"
#include "math/math_renderer.h"
#include "session/markdown_text.h"

#include <QImage>
#include <QScopedValueRollback>
#include <QSet>
#include <QStringView>
#include <QTextCharFormat>
#include <QTextDocument>
#include <QTextImageFormat>
#include <QUrl>

#include <algorithm>
#include <cmath>
#include <utility>

using namespace Qt::StringLiterals;

namespace
{

constexpr qreal DefaultFontSizePx = 15.0;
constexpr qreal DefaultDpr = 1.0;
const QString DefaultFgHex = u"#1d1d1f"_s;

} // namespace

InlineMathDecorator::InlineMathDecorator(QObject* parent)
	: QObject(parent)
{
	m_refreshTimer.setSingleShot(true);
	m_refreshTimer.setInterval(0);
	connect(&m_refreshTimer, &QTimer::timeout, this, &InlineMathDecorator::rebuildAndRender);
}

InlineMathDecorator::~InlineMathDecorator()
{
	m_refreshTimer.stop();
	if(m_textDocument)
	{
		disconnect(m_textDocument, &QTextDocument::contentsChange, this, &InlineMathDecorator::onDocumentContentsChange);
	}
	if(m_mathService)
	{
		disconnect(m_mathService, &refgui::math::MathService::formulaFinished, this, &InlineMathDecorator::onFormulaFinished);
	}
}

void InlineMathDecorator::setDocument(QQuickTextDocument* document)
{
	if(m_document == document)
	{
		return;
	}
	if(m_textDocument)
	{
		disconnect(m_textDocument, &QTextDocument::contentsChange, this, &InlineMathDecorator::onDocumentContentsChange);
	}
	m_document = document;
	m_textDocument = document ? document->textDocument() : nullptr;
	if(m_textDocument)
	{
		connect(m_textDocument, &QTextDocument::contentsChange, this, &InlineMathDecorator::onDocumentContentsChange);
	}
	m_spans.clear();
	m_needsRescan = true;
	scheduleRebuild();
	emit documentChanged();
}

void InlineMathDecorator::setSourceMarkdown(const QString& markdown)
{
	if(m_sourceMarkdown == markdown)
	{
		return;
	}
	m_sourceMarkdown = markdown;
	m_spans.clear();
	m_needsRescan = true;
	scheduleRebuild();
	emit sourceMarkdownChanged();
}

void InlineMathDecorator::setMathService(QObject* service)
{
	if(m_rawMathService == service)
	{
		return;
	}
	if(m_mathService)
	{
		disconnect(m_mathService, &refgui::math::MathService::formulaFinished, this, &InlineMathDecorator::onFormulaFinished);
	}
	m_rawMathService = service;
	m_mathService = qobject_cast<refgui::math::MathService*>(service);
	if(m_mathService)
	{
		connect(m_mathService, &refgui::math::MathService::formulaFinished, this, &InlineMathDecorator::onFormulaFinished);
	}
	m_spans.clear();
	m_needsRescan = true;
	scheduleRebuild();
	emit mathServiceChanged();
}

void InlineMathDecorator::setColor(const QColor& color)
{
	if(m_color == color)
	{
		return;
	}
	m_color = color;
	if(!m_streaming)
	{
		if(m_needsRescan)
		{
			scheduleRebuild();
		}
		else if(!m_spans.isEmpty())
		{
			requestOrApplyAllSpans();
		}
	}
	emit colorChanged();
}

void InlineMathDecorator::setFontSize(qreal fontSize)
{
	const qreal sanitized = (std::isfinite(fontSize) && fontSize > 0.0) ? fontSize : DefaultFontSizePx;
	if(qFuzzyCompare(m_fontSize, sanitized))
	{
		return;
	}
	m_fontSize = sanitized;
	if(!m_streaming)
	{
		if(m_needsRescan)
		{
			scheduleRebuild();
		}
		else if(!m_spans.isEmpty())
		{
			requestOrApplyAllSpans();
		}
	}
	emit fontSizeChanged();
}

void InlineMathDecorator::setStreaming(bool streaming)
{
	if(m_streaming == streaming)
	{
		return;
	}
	m_streaming = streaming;
	if(m_streaming)
	{
		m_refreshTimer.stop();
		m_spans.clear();
		m_needsRescan = true;
	}
	else
	{
		scheduleRebuild();
	}
	emit streamingChanged();
}

void InlineMathDecorator::setDevicePixelRatio(qreal dpr)
{
	const qreal sanitized = (std::isfinite(dpr) && dpr > 0.0) ? dpr : DefaultDpr;
	if(qFuzzyCompare(m_devicePixelRatio, sanitized))
	{
		return;
	}
	m_devicePixelRatio = sanitized;
	if(!m_streaming)
	{
		if(m_needsRescan)
		{
			scheduleRebuild();
		}
		else if(!m_spans.isEmpty())
		{
			requestOrApplyAllSpans();
		}
	}
	emit devicePixelRatioChanged();
}

void InlineMathDecorator::scheduleRebuild()
{
	if(m_streaming || !m_textDocument || !m_mathService || !m_mathService->isAvailable())
	{
		return;
	}
	if(!m_refreshTimer.isActive())
	{
		m_refreshTimer.start();
	}
}

void InlineMathDecorator::onDocumentContentsChange(int /*position*/, int charsRemoved, int charsAdded)
{
	if(m_applying || (charsRemoved == 0 && charsAdded == 0))
	{
		return;
	}
	m_spans.clear();
	m_needsRescan = true;
	scheduleRebuild();
}

void InlineMathDecorator::rebuildAndRender()
{
	m_needsRescan = false;
	m_spans.clear();
	if(m_streaming || !m_textDocument || !m_mathService || !m_mathService->isAvailable() || m_sourceMarkdown.isEmpty())
	{
		return;
	}

	const refgui::session::PreparedInlineMath prepared = refgui::session::prepareInlineMath(m_sourceMarkdown);
	if(prepared.spans.isEmpty())
	{
		return;
	}

	QTextDocument probeDoc;
	probeDoc.setMarkdown(prepared.markedMarkdown);
	refgui::session::stripCjkEmphasisSentinel(&probeDoc, m_sourceMarkdown);
	const QString probeText = probeDoc.toPlainText();
	const QString realText = m_textDocument->toPlainText();

	QTextDocument scratchDoc;
	QList<ManagedSpan> located;
	located.reserve(prepared.spans.size());

	qsizetype pPos = 0;
	qsizetype rPos = 0;
	for(const refgui::session::InlineMathSpan& span : prepared.spans)
	{
		const qsizetype markerPos = probeText.indexOf(span.marker, pPos);
		if(markerPos < 0)
		{
			return;
		}
		const qsizetype prefixLen = markerPos - pPos;
		if(rPos + prefixLen > realText.size()
		   || QStringView(realText).sliced(rPos, prefixLen) != QStringView(probeText).sliced(pPos, prefixLen))
		{
			return;
		}
		pPos = markerPos + span.marker.size();
		rPos += prefixLen;

		QString expectedPlain;
		if(!span.fallbackMarkdown.isEmpty())
		{
			scratchDoc.setMarkdown(u"x "_s + span.fallbackMarkdown);
			const QString scratchPlain = scratchDoc.toPlainText();
			expectedPlain = scratchPlain.size() >= 2 ? scratchPlain.sliced(2) : QString{};
		}
		if(rPos + expectedPlain.size() > realText.size()
		   || QStringView(realText).sliced(rPos, expectedPlain.size()) != expectedPlain)
		{
			return;
		}

		QTextCursor cursor(m_textDocument);
		cursor.setPosition(static_cast<int>(rPos));
		cursor.setPosition(static_cast<int>(rPos + expectedPlain.size()), QTextCursor::KeepAnchor);
		located.append(ManagedSpan{span.tex, {}, {}, std::move(cursor), false});
		rPos += expectedPlain.size();
	}

	if(QStringView(realText).sliced(rPos) != QStringView(probeText).sliced(pPos))
	{
		return;
	}

	m_spans = std::move(located);
	requestOrApplyAllSpans();
}

void InlineMathDecorator::requestOrApplyAllSpans()
{
	if(m_streaming || !m_textDocument || !m_mathService || !m_mathService->isAvailable() || m_spans.isEmpty())
	{
		return;
	}

	const QString fgHex = effectiveFgHex();
	const qreal fontPx = effectiveFontSize();
	QSet<QString> requestedKeys;

	for(qsizetype i = 0; i < m_spans.size(); ++i)
	{
		const QString key = m_mathService->keyFor(m_spans[i].tex, fgHex, fontPx, false);
		m_spans[i].currentKey = key;
		if(const std::optional<refgui::math::MathService::CachedEntry> cached = m_mathService->lookupCached(key))
		{
			if(cached->ok)
			{
				applySpanImage(i, key, cached->svg, cached->logicalSize);
			}
			continue;
		}
		if(!requestedKeys.contains(key))
		{
			requestedKeys.insert(key);
			m_mathService->requestRender(key);
		}
	}
}

void InlineMathDecorator::onFormulaFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& /*error*/)
{
	if(!ok || m_streaming || !m_textDocument || m_spans.isEmpty())
	{
		return;
	}
	for(qsizetype i = 0; i < m_spans.size(); ++i)
	{
		if(m_spans[i].currentKey == key)
		{
			applySpanImage(i, key, svg, logicalSize);
		}
	}
}

void InlineMathDecorator::applySpanImage(qsizetype index, const QString& key, const QByteArray& svg, const QSizeF& logicalSize)
{
	if(!m_textDocument || index < 0 || index >= m_spans.size())
	{
		return;
	}
	ManagedSpan& span = m_spans[index];
	if(span.currentKey != key)
	{
		return;
	}

	const qreal dpr = effectiveDpr();
	const qreal renderDpr = std::max<qreal>(2.0, dpr);
	const int dprPercent = std::max(100, static_cast<int>(std::lround(renderDpr * 100.0)));
	const QString resName = u"inlinemath:///inline-math-%1-%2.png"_s.arg(key).arg(dprPercent);
	if(span.replaced && span.appliedResName == resName)
	{
		return;
	}

	QImage image = refgui::math::rasterizeMathSvg(svg, logicalSize, renderDpr, {});
	if(image.isNull())
	{
		return;
	}
	image.setDevicePixelRatio(renderDpr);

	const QScopedValueRollback guard(m_applying, true);
	m_textDocument->addResource(QTextDocument::ImageResource, QUrl(resName), image);

	QTextImageFormat fmt;
	const QTextCharFormat prevFmt = span.cursor.charFormat();
	if(prevFmt.isAnchor())
	{
		fmt.setAnchor(true);
		fmt.setAnchorHref(prevFmt.anchorHref());
	}
	fmt.setName(resName);
	fmt.setWidth(static_cast<qreal>(image.width()) / renderDpr);
	fmt.setHeight(static_cast<qreal>(image.height()) / renderDpr);
	fmt.setVerticalAlignment(QTextCharFormat::AlignMiddle);

	span.cursor.beginEditBlock();
	span.cursor.insertImage(fmt);
	const int imagePos = span.cursor.position() - 1;
	if(imagePos >= 0)
	{
		span.cursor.setPosition(imagePos);
		span.cursor.setPosition(imagePos + 1, QTextCursor::KeepAnchor);
	}
	span.replaced = true;
	span.cursor.endEditBlock();
	span.appliedResName = resName;
}

QString InlineMathDecorator::effectiveFgHex() const
{
	return m_color.isValid() ? m_color.name(QColor::HexRgb) : DefaultFgHex;
}

qreal InlineMathDecorator::effectiveFontSize() const
{
	return (std::isfinite(m_fontSize) && m_fontSize > 0.0) ? m_fontSize : DefaultFontSizePx;
}

qreal InlineMathDecorator::effectiveDpr() const
{
	return (std::isfinite(m_devicePixelRatio) && m_devicePixelRatio > 0.0) ? m_devicePixelRatio : DefaultDpr;
}
