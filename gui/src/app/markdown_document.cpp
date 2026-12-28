#include "markdown_document.h"

#include "math/math_image_provider.h"
#include "math/math_renderer.h"
#include "session/stream_commit.h"

#include <QByteArray>
#include <QImage>
#include <QSet>
#include <QSizeF>
#include <QStringView>
#include <QTextCharFormat>
#include <QTextDocument>
#include <QTextFormat>
#include <QTextImageFormat>
#include <QUrl>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstddef>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;

namespace
{

constexpr qreal DefaultFontSizePx = 15.0;
constexpr qreal DefaultDpr = 1.0;
constexpr qreal MinMathRenderDpr = 2.0;
constexpr std::array<qreal, 7> FontSizeAdjustmentScale{0.7, 0.8, 1.0, 1.2, 1.5, 2.0, 2.4};
const QString DefaultFgHex = u"#1d1d1f"_s;

qreal scaledFontSizePx(qreal basePx, const QTextCharFormat& format)
{
	if(!format.hasProperty(QTextFormat::FontSizeAdjustment))
	{
		return basePx;
	}
	const int adj = format.intProperty(QTextFormat::FontSizeAdjustment);
	const auto idx = static_cast<std::size_t>(std::clamp(adj + 2, 0, 6));
	return basePx * FontSizeAdjustmentScale[idx];
}

} // namespace

MarkdownDocument::MarkdownDocument(QObject* parent)
	: QObject(parent)
{
}

MarkdownDocument::~MarkdownDocument()
{
	resetImages();
	if(m_mathService)
	{
		disconnect(m_mathService, &refgui::math::MathService::formulaFinished, this, &MarkdownDocument::onFormulaFinished);
	}
}

void MarkdownDocument::componentComplete()
{
	m_completed = true;
	fullImport();
}

void MarkdownDocument::setDocument(QQuickTextDocument* document)
{
	if(m_document == document)
	{
		return;
	}
	m_document = document;
	m_textDocument = document ? document->textDocument() : nullptr;
	if(m_textDocument)
	{
		m_textDocument->setUndoRedoEnabled(false);
	}
	resetImportState();
	fullImport();
	emit documentChanged();
}

void MarkdownDocument::setEnabled(bool enabled)
{
	if(m_enabled == enabled)
	{
		return;
	}
	m_enabled = enabled;
	if(!m_enabled)
	{
		resetImportState();
	}
	else
	{
		fullImport();
	}
	emit enabledChanged();
}

void MarkdownDocument::setSource(const QString& source)
{
	if(m_source == source)
	{
		return;
	}
	m_source = source;
	update();
	emit sourceChanged();
}

void MarkdownDocument::setStreaming(bool streaming)
{
	if(m_streaming == streaming)
	{
		return;
	}
	m_streaming = streaming;
	update();
	emit streamingChanged();
}

void MarkdownDocument::setLinkColor(const QColor& color)
{
	if(m_linkColor == color)
	{
		return;
	}
	m_linkColor = color;
	fullImport();
	emit linkColorChanged();
}

void MarkdownDocument::setCodeBackground(const QColor& color)
{
	if(m_codeBackground == color)
	{
		return;
	}
	m_codeBackground = color;
	fullImport();
	emit codeBackgroundChanged();
}

void MarkdownDocument::setMarkBackground(const QColor& color)
{
	if(m_markBackground == color)
	{
		return;
	}
	m_markBackground = color;
	fullImport();
	emit markBackgroundChanged();
}

void MarkdownDocument::setQuoteColor(const QColor& color)
{
	if(m_quoteColor == color)
	{
		return;
	}
	m_quoteColor = color;
	fullImport();
	emit quoteColorChanged();
}

void MarkdownDocument::setMonoFamily(const QString& family)
{
	if(m_monoFamily == family)
	{
		return;
	}
	m_monoFamily = family;
	fullImport();
	emit monoFamilyChanged();
}

void MarkdownDocument::setTextColor(const QColor& color)
{
	if(m_textColor == color)
	{
		return;
	}
	m_textColor = color;
	renderPendingMath();
	emit textColorChanged();
}

void MarkdownDocument::setFontSize(qreal fontSize)
{
	const qreal sanitized = (std::isfinite(fontSize) && fontSize > 0.0) ? fontSize : DefaultFontSizePx;
	if(qFuzzyCompare(m_fontSize, sanitized))
	{
		return;
	}
	m_fontSize = sanitized;
	renderPendingMath();
	emit fontSizeChanged();
}

void MarkdownDocument::setDevicePixelRatio(qreal dpr)
{
	const qreal sanitized = (std::isfinite(dpr) && dpr > 0.0) ? dpr : DefaultDpr;
	if(qFuzzyCompare(m_devicePixelRatio, sanitized))
	{
		return;
	}
	m_devicePixelRatio = sanitized;
	if(!m_images.isEmpty())
	{
		fullImport();
	}
	else
	{
		renderPendingMath();
	}
	emit devicePixelRatioChanged();
}

QObject* MarkdownDocument::mathService() const
{
	return m_mathService.data();
}

void MarkdownDocument::setMathService(QObject* service)
{
	auto* nextService = qobject_cast<refgui::math::MathService*>(service);
	if(m_mathService == nextService)
	{
		return;
	}
	if(m_mathService)
	{
		disconnect(m_mathService, &refgui::math::MathService::formulaFinished, this, &MarkdownDocument::onFormulaFinished);
	}
	m_mathService = nextService;
	if(m_mathService)
	{
		connect(m_mathService, &refgui::math::MathService::formulaFinished, this, &MarkdownDocument::onFormulaFinished);
	}
	renderPendingMath();
	emit mathServiceChanged();
}

void MarkdownDocument::resetImportState()
{
	resetImages();
	m_importedSource.clear();
	m_committedOffset = 0;
	m_tailBlockNumber = 0;
	m_context = {};
	m_committedMath.clear();
	m_tailMath.clear();
}

void MarkdownDocument::fullImport()
{
	if(!m_completed || !m_enabled || !m_textDocument)
	{
		return;
	}

	const bool hadImages = !m_images.isEmpty();
	resetImages();
	const bool preview = !m_streaming && !m_imageContext.isEmpty() && m_source.contains(u"![");
	QString source = m_source;
	if(preview)
	{
		const auto references = m_imageContext.value(u"references"_s).value<refgui::session::ImageReferences>();
		source = references.source(m_source);
		m_context = refgui::session::importContextFor(source);
		m_context.previewAttributes = references.pool;
	}
	else
	{
		m_context = refgui::session::importContextFor(source);
	}
	const bool singlePass = preview || (!m_streaming && refgui::session::hasLinkReferenceDefinition(m_source));
	const qsizetype commit = singlePass ? 0 : refgui::session::findSafeCommitOffset(m_source);
	const refgui::session::MarkdownStyle style = currentStyle();

	if(commit == 0)
	{
		refgui::session::ImportResult result = refgui::session::importMarkdown(
			m_textDocument,
			source,
			style,
			m_context);
		m_tailBlockNumber = 0;
		m_committedMath.clear();
		if(preview)
		{
			prepareImages(result);
		}
		else
		{
			m_tailMath = makeMathSpans(result.inlineMath);
		}
	}
	else
	{
		const refgui::session::ImportResult committedResult = refgui::session::importMarkdown(
			m_textDocument,
			QStringView(m_source).first(commit),
			style,
			m_context);
		m_tailBlockNumber = committedResult.nextBlockNumber;
		m_committedMath = makeMathSpans(committedResult.inlineMath);

		const QStringView tail = QStringView(m_source).sliced(commit);
		if(!tail.isEmpty())
		{
			const refgui::session::ImportResult tailResult = refgui::session::appendMarkdown(
				m_textDocument,
				m_tailBlockNumber,
				tail,
				style,
				m_context);
			m_tailMath = makeMathSpans(tailResult.inlineMath);
		}
		else
		{
			m_tailMath.clear();
		}
	}

	if(hadImages || !m_images.isEmpty())
	{
		emit imageActionsChanged();
	}
	m_committedOffset = commit;
	m_importedSource = m_source;
	renderPendingMath();
}

void MarkdownDocument::update()
{
	if(!m_completed || !m_enabled || !m_textDocument)
	{
		return;
	}

	const bool full = !m_images.isEmpty() || (!m_streaming && !m_imageContext.isEmpty())
	                  || m_importedSource.isEmpty()
	                  || !m_source.startsWith(m_importedSource)
	                  || refgui::session::importContextFor(m_source) != m_context
	                  || (!m_streaming && refgui::session::hasLinkReferenceDefinition(m_source));
	if(full)
	{
		fullImport();
		return;
	}

	if(m_source == m_importedSource)
	{
		if(!m_streaming)
		{
			renderPendingMath();
		}
		return;
	}

	const QStringView tail = QStringView(m_source).sliced(m_committedOffset);
	const qsizetype delta = refgui::session::findSafeCommitOffset(tail);
	if(!tail.isEmpty())
	{
		const refgui::session::MarkdownStyle style = currentStyle();
		QTextCursor editCursor(m_textDocument);
		editCursor.beginEditBlock();
		if(delta > 0)
		{
			const refgui::session::ImportResult committedResult = refgui::session::appendMarkdown(
				m_textDocument,
				m_tailBlockNumber,
				tail.first(delta),
				style,
				m_context);
			m_tailBlockNumber = committedResult.nextBlockNumber;
			m_committedMath.append(makeMathSpans(committedResult.inlineMath));
		}
		const QStringView rest = tail.sliced(delta);
		if(!rest.isEmpty())
		{
			const refgui::session::ImportResult tailResult = refgui::session::appendMarkdown(
				m_textDocument,
				m_tailBlockNumber,
				rest,
				style,
				m_context);
			m_tailMath = makeMathSpans(tailResult.inlineMath);
		}
		else
		{
			m_tailMath.clear();
		}
		editCursor.endEditBlock();
	}

	m_committedOffset += delta;
	m_importedSource = m_source;
	renderPendingMath();
}

void MarkdownDocument::renderPendingMath()
{
	if(!m_completed || !m_enabled || !m_textDocument || !m_mathService || !m_mathService->isAvailable()
	   || (m_committedMath.isEmpty() && (m_streaming || m_tailMath.isEmpty())))
	{
		return;
	}

	const QString fgHex = effectiveFgHex();
	QSet<QString> requestedKeys;
	renderMathSpans(m_committedMath, fgHex, requestedKeys);
	if(!m_streaming)
	{
		renderMathSpans(m_tailMath, fgHex, requestedKeys);
	}
}

void MarkdownDocument::renderMathSpans(QList<MathSpan>& spans, const QString& fgHex, QSet<QString>& requestedKeys)
{
	for(MathSpan& span : spans)
	{
		const qreal fontPx = scaledFontSizePx(m_fontSize, span.cursor.charFormat());
		const QString key = m_mathService->keyFor(span.tex, fgHex, fontPx, false);
		span.currentKey = key;
		if(const std::optional<refgui::math::MathService::CachedEntry> cached = m_mathService->lookupCached(key))
		{
			if(cached->ok)
			{
				applySpanImage(span, key, cached->svg, cached->logicalSize);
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

void MarkdownDocument::applySpanImage(MathSpan& span, const QString& key, const QByteArray& svg, const QSizeF& logicalSize)
{
	if(!m_textDocument || span.currentKey != key)
	{
		return;
	}

	const qreal renderDpr = std::max<qreal>(MinMathRenderDpr, m_devicePixelRatio);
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

	m_textDocument->addResource(QTextDocument::ImageResource, QUrl(resName), image);

	QTextImageFormat fmt;
	const QTextCharFormat prevFmt = span.cursor.charFormat();
	if(prevFmt.isAnchor())
	{
		fmt.setAnchor(true);
		fmt.setAnchorHref(prevFmt.anchorHref());
	}
	if(prevFmt.hasProperty(QTextFormat::FontSizeAdjustment))
	{
		fmt.setProperty(QTextFormat::FontSizeAdjustment, prevFmt.property(QTextFormat::FontSizeAdjustment));
	}
	fmt.setName(resName);
	fmt.setWidth(static_cast<qreal>(image.width()) / renderDpr);
	fmt.setHeight(static_cast<qreal>(image.height()) / renderDpr);
	fmt.setVerticalAlignment(QTextCharFormat::AlignMiddle);

	const int start = span.cursor.selectionStart();
	span.cursor.beginEditBlock();
	span.cursor.insertImage(fmt);
	span.cursor.setPosition(start);
	span.cursor.setPosition(start + 1, QTextCursor::KeepAnchor);
	span.cursor.endEditBlock();
	span.replaced = true;
	span.appliedResName = resName;
	if(!m_images.isEmpty())
	{
		emit imageActionsChanged();
	}
}

void MarkdownDocument::onFormulaFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& /*error*/)
{
	if(!ok || !m_enabled || !m_textDocument || (m_committedMath.isEmpty() && (m_streaming || m_tailMath.isEmpty())))
	{
		return;
	}
	const auto applyMatching = [this, &key, &svg, &logicalSize](QList<MathSpan>& spans) {
		for(MathSpan& span : spans)
		{
			if(span.currentKey == key)
			{
				applySpanImage(span, key, svg, logicalSize);
			}
		}
	};
	applyMatching(m_committedMath);
	if(!m_streaming)
	{
		applyMatching(m_tailMath);
	}
}

refgui::session::MarkdownStyle MarkdownDocument::currentStyle() const
{
	return {m_monoFamily, m_linkColor, m_codeBackground, m_quoteColor, m_markBackground};
}

QList<MarkdownDocument::MathSpan> MarkdownDocument::makeMathSpans(const QList<refgui::session::InlineMathAnchor>& anchors) const
{
	QList<MathSpan> spans;
	spans.reserve(anchors.size());
	for(const refgui::session::InlineMathAnchor& anchor : anchors)
	{
		QTextCursor cursor(m_textDocument);
		cursor.setPosition(anchor.start);
		cursor.setPosition(anchor.start + anchor.length, QTextCursor::KeepAnchor);
		cursor.setKeepPositionOnInsert(true);
		spans.append(MathSpan{anchor.tex, std::move(cursor), {}, {}, false});
	}
	return spans;
}

QString MarkdownDocument::effectiveFgHex() const
{
	return m_textColor.isValid() ? m_textColor.name(QColor::HexRgb) : DefaultFgHex;
}
