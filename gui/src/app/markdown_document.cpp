#include "markdown_document.h"

#include "math/math_image_provider.h"
#include "math/math_renderer.h"
#include "session/stream_commit.h"

#include <QAbstractTextDocumentLayout>
#include <QByteArray>
#include <QCache>
#include <QFontMetricsF>
#include <QGlyphRun>
#include <QImage>
#include <QPainterPath>
#include <QRawFont>
#include <QScopedValueRollback>
#include <QSet>
#include <QSizeF>
#include <QStringView>
#include <QTextCharFormat>
#include <QTextDocument>
#include <QTextFormat>
#include <QTextImageFormat>
#include <QTextLayout>
#include <QUrl>
#include <QtGlobal>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstddef>
#include <limits>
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

struct CheckboxMetrics
{
	QRectF interior;
	qreal ascent = 0;
	qreal space = 0;
	qreal advance = 0;
};

// Match QQuickTextNodeEngine::addTextBlock: the checkbox is a separate
// single-glyph layout. Starting with Qt 6.12, QQuickTextNodeEngine aligns
// that marker's baseline with the block's first line.
CheckboxMetrics measureCheckbox(const QFont& font)
{
	CheckboxMetrics computed;
	const QFontMetricsF metrics(font);
	computed.space = metrics.horizontalAdvance(QChar(u' '));
	computed.advance = metrics.horizontalAdvance(u"\u2610"_s);

	QTextLayout marker(u"\u2610"_s, font);
	marker.beginLayout();
	QTextLine markerLine = marker.createLine();
	if(markerLine.isValid())
	{
		markerLine.setPosition(QPointF(0, 0));
	}
	marker.endLayout();
	if(markerLine.isValid())
	{
		computed.ascent = markerLine.ascent();
	}

	const auto runs = marker.glyphRuns();
	if(runs.isEmpty())
	{
		return computed;
	}
	const auto& run = runs.first();
	const auto glyphs = run.glyphIndexes();
	const auto positions = run.positions();
	if(glyphs.isEmpty() || glyphs.first() == 0 || positions.isEmpty())
	{
		return computed;
	}
	// Use the resolved (possibly fallback) font, including its side bearings.
	const QRawFont resolved = run.rawFont();
	const auto path = resolved.pathForGlyph(glyphs.first());
	const QRectF ink = path.isEmpty() ? resolved.boundingRect(glyphs.first()) : path.boundingRect();
	const auto contours = path.toSubpathPolygons();
	for(const auto& contour : contours)
	{
		const QRectF hole = contour.boundingRect();
		if(hole.contains(ink.center()) && hole.width() < ink.width() && hole.height() < ink.height())
		{
			computed.interior = hole.translated(positions.first());
			return computed;
		}
	}
	const qreal stroke = std::max(resolved.lineThickness(), ink.width() / 10);
	computed.interior = ink.adjusted(stroke, stroke, -stroke, -stroke).translated(positions.first());
	return computed;
}

CheckboxMetrics checkboxMetricsFor(const QFont& font)
{
	static QCache<QString, CheckboxMetrics> cache(64);
	const QString key = font.key();
	if(const auto* cached = cache.object(key))
	{
		return *cached;
	}
	const CheckboxMetrics computed = measureCheckbox(font);
	cache.insert(key, new CheckboxMetrics(computed));
	return computed;
}

bool stylesEqual(const refgui::session::MarkdownStyle& a, const refgui::session::MarkdownStyle& b)
{
	return a.monoFamily == b.monoFamily
	       && a.linkColor == b.linkColor
	       && a.codeBackground == b.codeBackground
	       && a.quoteColor == b.quoteColor
	       && a.markBackground == b.markBackground
	       && a.embedCodeBlocks == b.embedCodeBlocks;
}

} // namespace

MarkdownDocument::MarkdownDocument(QObject* parent)
	: QObject(parent)
{
	m_updateTimer.setSingleShot(true);
	m_updateTimer.setInterval(0);
	connect(&m_updateTimer, &QTimer::timeout, this, &MarkdownDocument::flushUpdate);

	m_layoutTimer.setSingleShot(true);
	connect(&m_layoutTimer, &QTimer::timeout, this, &MarkdownDocument::refreshTaskLayout);
}

MarkdownDocument::~MarkdownDocument()
{
	m_updateTimer.stop();
	m_layoutTimer.stop();
	resetImages();
	if(m_mathService)
	{
		disconnect(m_mathService, &refgui::math::MathService::formulaFinished, this, &MarkdownDocument::onFormulaFinished);
	}
}

void MarkdownDocument::componentComplete()
{
	m_completed = true;
	m_pendingUpdate = PendingUpdate::None;
	m_updateTimer.stop();
	fullImport();
}

void MarkdownDocument::setDocument(QQuickTextDocument* document)
{
	QTextDocument* text = document ? document->textDocument() : nullptr;
	if(m_document == document && m_textDocument == text)
	{
		return;
	}
	if(m_document)
	{
		disconnect(m_document, nullptr, this, nullptr);
	}
	if(m_textDocument)
	{
		disconnect(m_textDocument->documentLayout(), nullptr, this, nullptr);
		disconnect(m_textDocument, nullptr, this, nullptr);
	}
	resetImportState();
	m_document = document;
	m_textDocument = text;
	if(document)
	{
		connect(document, &QQuickTextDocument::textDocumentChanged, this, [this] { setDocument(m_document); });
		connect(document, &QObject::destroyed, this, [this] { setDocument(nullptr); });
	}
	if(text)
	{
		text->setUndoRedoEnabled(false);
		connect(text, &QObject::destroyed, this, &MarkdownDocument::resetImportState);
		connect(text, &QTextDocument::contentsChanged, this, [this] {
			if(!m_updatingCodeHeight)
			{
				m_codeModelDirty = true;
			}
			scheduleTaskLayout();
		});
		auto* layout = text->documentLayout();
		connect(layout, &QAbstractTextDocumentLayout::update, this, &MarkdownDocument::scheduleTaskLayout);
		connect(layout, &QAbstractTextDocumentLayout::documentSizeChanged, this, &MarkdownDocument::scheduleTaskLayout);
	}
	scheduleUpdate(PendingUpdate::Full);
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
		scheduleUpdate(PendingUpdate::Full);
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
	scheduleUpdate(PendingUpdate::Incremental);
	emit sourceChanged();
}

void MarkdownDocument::setStreaming(bool streaming)
{
	if(m_streaming == streaming)
	{
		return;
	}
	m_streaming = streaming;
	scheduleUpdate(PendingUpdate::Incremental);
	emit streamingChanged();
}

void MarkdownDocument::setLinkColor(const QColor& color)
{
	if(m_linkColor == color)
	{
		return;
	}
	m_linkColor = color;
	scheduleUpdate(PendingUpdate::Full);
	emit linkColorChanged();
}

void MarkdownDocument::setCodeBackground(const QColor& color)
{
	if(m_codeBackground == color)
	{
		return;
	}
	m_codeBackground = color;
	scheduleUpdate(PendingUpdate::Full);
	emit codeBackgroundChanged();
}

void MarkdownDocument::setMarkBackground(const QColor& color)
{
	if(m_markBackground == color)
	{
		return;
	}
	m_markBackground = color;
	scheduleUpdate(PendingUpdate::Full);
	emit markBackgroundChanged();
}

void MarkdownDocument::setQuoteColor(const QColor& color)
{
	if(m_quoteColor == color)
	{
		return;
	}
	m_quoteColor = color;
	scheduleUpdate(PendingUpdate::Full);
	emit quoteColorChanged();
}

void MarkdownDocument::setMonoFamily(const QString& family)
{
	if(m_monoFamily == family)
	{
		return;
	}
	m_monoFamily = family;
	scheduleUpdate(PendingUpdate::Full);
	emit monoFamilyChanged();
}

void MarkdownDocument::setTextColor(const QColor& color)
{
	if(m_textColor == color)
	{
		return;
	}
	m_textColor = color;
	scheduleUpdate(PendingUpdate::Math);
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
	for(auto& span : m_code)
	{
		span.appliedHeight = -1.0;
	}
	scheduleUpdate(PendingUpdate::Math);
	scheduleTaskLayout();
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
	scheduleUpdate(!m_images.isEmpty() ? PendingUpdate::Full : PendingUpdate::Math);
	scheduleTaskLayout();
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
	scheduleUpdate(PendingUpdate::Math);
	emit mathServiceChanged();
}

void MarkdownDocument::scheduleUpdate(PendingUpdate kind)
{
	if(!m_completed || !m_enabled || !m_textDocument)
	{
		return;
	}
	if(static_cast<int>(kind) > static_cast<int>(m_pendingUpdate))
	{
		m_pendingUpdate = kind;
	}
	if(!m_updateTimer.isActive())
	{
		m_updateTimer.start();
	}
}

void MarkdownDocument::flushUpdate()
{
	const PendingUpdate pending = m_pendingUpdate;
	m_pendingUpdate = PendingUpdate::None;
	m_updateTimer.stop();
	if(pending == PendingUpdate::None || !m_completed || !m_enabled || !m_textDocument)
	{
		return;
	}
	if(pending == PendingUpdate::Math)
	{
		if(m_hasImported)
		{
			renderPendingMath();
		}
		else
		{
			fullImport();
		}
		return;
	}

	const bool preview = !m_streaming && !m_imageContext.isEmpty() && m_source.contains(u"![");
	const refgui::session::MarkdownStyle style = currentStyle();
	const bool styleChanged = !m_hasImported || !stylesEqual(style, m_importedStyle);
	const bool dprChangedForImages = !m_images.isEmpty() && !qFuzzyCompare(m_devicePixelRatio, m_importedImageDpr);
	const bool previewChanged = !m_hasImported || preview != m_importedPreview
	                            || (preview && m_imageContext != m_importedImageContext)
	                            || dprChangedForImages;
	const bool resolveRefs = !m_streaming && refgui::session::hasLinkReferenceDefinition(m_source);
	const bool refsNeedFull = resolveRefs && (!m_importedResolvedRefs || m_source != m_importedSource);

	if(pending == PendingUpdate::Full)
	{
		if(!m_hasImported || styleChanged || previewChanged || refsNeedFull || m_source != m_importedSource)
		{
			fullImport();
		}
		else
		{
			renderPendingMath();
		}
		return;
	}

	if(styleChanged || previewChanged || refsNeedFull)
	{
		fullImport();
		return;
	}
	if(m_source == m_importedSource)
	{
		renderPendingMath();
		return;
	}
	update();
}

void MarkdownDocument::resetImportState()
{
	m_updateTimer.stop();
	m_pendingUpdate = PendingUpdate::None;
	m_hasImported = false;
	m_importedStyle = {};
	m_importedPreview = false;
	m_importedImageContext.clear();
	m_importedImageDpr = DefaultDpr;
	m_importedResolvedRefs = false;
	const bool hadImages = !m_images.isEmpty();
	resetImages();
	m_importedSource.clear();
	m_committedOffset = 0;
	m_tailBlockNumber = 0;
	m_context = {};
	m_committedMath.clear();
	m_tailMath.clear();
	m_layoutTimer.stop();
	m_taskBlocks.clear();
	m_taskOrigins.clear();
	m_code.clear();
	m_codeIndexById.clear();
	m_codeModel.clear();
	m_codeModelDirty = false;
	m_codeOrigins.clear();
	if(hadImages)
	{
		emit imageActionsChanged();
	}
	if(!m_taskDecorations.isEmpty())
	{
		m_taskDecorations.clear();
		emit taskDecorationsChanged();
	}
	if(!m_publishedCode.isEmpty())
	{
		m_publishedCode.clear();
		emit codeBlocksChanged();
	}
}

void MarkdownDocument::fullImport()
{
	if(!m_completed || !m_enabled || !m_textDocument)
	{
		return;
	}

	const bool sameSource = m_hasImported && m_source == m_importedSource;
	QList<CodeSpan> previousCode;
	if(sameSource)
	{
		previousCode = std::move(m_code);
	}
	qsizetype preservedCursor = 0;
	QList<std::pair<qsizetype, qreal>> pendingHeights;

	const bool hadImages = !m_images.isEmpty();
	resetImages();
	m_taskBlocks.clear();
	m_code.clear();
	m_codeIndexById.clear();
	m_codeModelDirty = true;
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
	const bool resolveRefs = !m_streaming && refgui::session::hasLinkReferenceDefinition(m_source);
	const bool singlePass = preview || resolveRefs;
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
		appendCodeBlocks(result, sameSource ? &previousCode : nullptr, &preservedCursor, &pendingHeights);
		restorePreservedCodeHeights(pendingHeights);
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
		appendCodeBlocks(committedResult, sameSource ? &previousCode : nullptr, &preservedCursor, &pendingHeights);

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
			appendCodeBlocks(tailResult, sameSource ? &previousCode : nullptr, &preservedCursor, &pendingHeights);
		}
		else
		{
			m_tailMath.clear();
		}
		restorePreservedCodeHeights(pendingHeights);
	}

	if(hadImages || !m_images.isEmpty())
	{
		emit imageActionsChanged();
	}
	m_committedOffset = commit;
	m_importedSource = m_source;
	m_importedStyle = style;
	m_importedPreview = preview;
	m_importedImageContext = preview ? m_imageContext : QVariantMap{};
	m_importedImageDpr = m_devicePixelRatio;
	m_importedResolvedRefs = resolveRefs;
	m_hasImported = true;
	renderPendingMath();
	refreshTaskBlocks(0);
}

void MarkdownDocument::update()
{
	if(!m_completed || !m_enabled || !m_textDocument)
	{
		return;
	}

	const bool preview = !m_streaming && !m_imageContext.isEmpty() && m_source.contains(u"![");
	const bool full = !m_images.isEmpty() || preview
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
		renderPendingMath();
		return;
	}

	const QStringView tail = QStringView(m_source).sliced(m_committedOffset);
	const qsizetype delta = refgui::session::findSafeCommitOffset(tail);
	if(!tail.isEmpty())
	{
		const int firstChanged = m_tailBlockNumber;
		m_codeModelDirty = true;
		while(!m_taskBlocks.isEmpty() && m_taskBlocks.constLast().blockNumber() >= firstChanged)
		{
			m_taskBlocks.removeLast();
		}
		QList<CodeSpan> poppedTail;
		while(!m_code.isEmpty() && m_code.constLast().cursor.blockNumber() >= firstChanged)
		{
			m_codeIndexById.remove(m_code.constLast().id);
			poppedTail.append(std::move(m_code.last()));
			m_code.removeLast();
		}
		std::reverse(poppedTail.begin(), poppedTail.end());
		qsizetype preservedCursor = 0;
		QList<std::pair<qsizetype, qreal>> pendingHeights;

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
			appendCodeBlocks(committedResult, &poppedTail, &preservedCursor, &pendingHeights);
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
			appendCodeBlocks(tailResult, &poppedTail, &preservedCursor, &pendingHeights);
		}
		else
		{
			m_tailMath.clear();
		}
		editCursor.endEditBlock();
		restorePreservedCodeHeights(pendingHeights);
		refreshTaskBlocks(firstChanged);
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

void MarkdownDocument::appendCodeBlocks(const refgui::session::ImportResult& result,
                                        QList<CodeSpan>* preserved,
                                        qsizetype* preservedCursor,
                                        QList<std::pair<qsizetype, qreal>>* pendingHeights)
{
	m_codeModelDirty = true;
	for(const auto& anchor : result.codeBlocks)
	{
		QTextCursor cursor(m_textDocument);
		cursor.setPosition(anchor.start);
		cursor.setKeepPositionOnInsert(true);
		int id = 0;
		qreal previousHeight = -1.0;
		if(preserved && preservedCursor && *preservedCursor < preserved->size()
		   && preserved->at(*preservedCursor).text == anchor.text)
		{
			id = preserved->at(*preservedCursor).id;
			previousHeight = preserved->at(*preservedCursor).appliedHeight;
			++(*preservedCursor);
		}
		if(id == 0)
		{
			// IDs are never reset on reimport or document replacement. A delayed
			// measurement from a dead delegate cannot resize its successor.
			id = m_nextCodeId;
			m_nextCodeId = m_nextCodeId == std::numeric_limits<int>::max() ? 1 : m_nextCodeId + 1;
		}
		const qsizetype idx = m_code.size();
		m_codeIndexById.insert(id, idx);
		m_code.append(CodeSpan{id, std::move(cursor), anchor.text, -1.0});
		if(pendingHeights && previousHeight > 0)
		{
			pendingHeights->append({idx, previousHeight});
		}
	}
}

void MarkdownDocument::restorePreservedCodeHeights(const QList<std::pair<qsizetype, qreal>>& pending)
{
	for(const auto& [idx, height] : pending)
	{
		if(idx < 0 || idx >= m_code.size() || height <= 0)
		{
			continue;
		}
		if(!applyCodeHeight(m_code[idx], height))
		{
			m_codeIndexById.remove(m_code[idx].id);
			const int id = m_nextCodeId;
			m_nextCodeId = m_nextCodeId == std::numeric_limits<int>::max() ? 1 : m_nextCodeId + 1;
			m_code[idx].id = id;
			m_codeIndexById.insert(id, idx);
			m_codeModelDirty = true;
		}
	}
}

bool MarkdownDocument::applyCodeHeight(CodeSpan& span, qreal height)
{
	if(!m_textDocument || !m_enabled || !std::isfinite(height) || height <= 0)
	{
		return false;
	}
	const qreal ceiled = std::ceil(height);
	if(span.appliedHeight == ceiled)
	{
		return true;
	}
	if(m_textDocument->characterAt(span.cursor.position()) != u'\u200B')
	{
		return false;
	}
	QTextCursor cursor(span.cursor);
	const auto block = cursor.block();
	m_textDocument->documentLayout()->blockBoundingRect(block);
	if(!block.layout()->lineCount())
	{
		return false;
	}
	// Add space *after* the natural line: MinimumHeight and FixedHeight
	// would move the caret (and the original list bullet) down the block.
	const auto line = block.layout()->lineAt(0);
	const qreal natural = std::ceil(line.ascent() + line.descent() + line.leading());
	const qreal extra = std::max<qreal>(0, ceiled - natural);
	auto format = block.blockFormat();
	span.appliedHeight = ceiled;
	if(format.lineHeight() == extra)
	{
		return true;
	}
	format.setLineHeight(extra, QTextBlockFormat::LineDistanceHeight);
	const QScopedValueRollback<bool> guard(m_updatingCodeHeight, true);
	cursor.setBlockFormat(format);
	if(!m_images.isEmpty())
	{
		emit imageActionsChanged();
	}
	return true;
}

QVariantList MarkdownDocument::codeBlocks() const
{
	// QML sequence indexing can call the getter once per delegate.
	if(!m_codeModelDirty)
	{
		return m_codeModel;
	}
	QVariantList blocks;
	blocks.reserve(m_code.size());
	for(const auto& span : m_code)
	{
		blocks.append(QVariantMap{{u"id"_s, span.id}, {u"position"_s, span.cursor.position()}, {u"text"_s, span.text}});
	}
	m_codeModel = std::move(blocks);
	m_codeModelDirty = false;
	return m_codeModel;
}

void MarkdownDocument::setCodeHeight(int id, qreal height)
{
	if(!m_textDocument || !m_enabled || !std::isfinite(height) || height <= 0)
	{
		return;
	}
	const auto it = m_codeIndexById.constFind(id);
	if(it == m_codeIndexById.constEnd())
	{
		return;
	}
	applyCodeHeight(m_code[it.value()], height);
}

void MarkdownDocument::refreshTaskBlocks(int fromBlockNumber)
{
	for(auto block = m_textDocument->findBlockByNumber(fromBlockNumber); block.isValid(); block = block.next())
	{
		if(block.blockFormat().hasProperty(refgui::session::TaskMarkProperty))
		{
			m_taskBlocks.append(block);
		}
	}
	scheduleTaskLayout();
}

void MarkdownDocument::scheduleTaskLayout()
{
	if(!m_layoutTimer.isActive() && (!m_taskBlocks.isEmpty() || !m_taskDecorations.isEmpty()
	                               || !m_code.isEmpty() || !m_publishedCode.isEmpty()))
	{
		m_layoutTimer.start();
	}
}

void MarkdownDocument::refreshTaskLayout()
{
	if(!m_enabled || !m_textDocument)
	{
		return;
	}
	auto* layout = m_textDocument->documentLayout();
	QList<QPointF> origins;
	QVariantList decorations;
	std::optional<QFont> lastFont;
	CheckboxMetrics checkboxMetrics;
	for(const auto& block : std::as_const(m_taskBlocks))
	{
		if(!block.isValid() || !block.textList())
		{
			continue;
		}
		const int mark = block.blockFormat().intProperty(refgui::session::TaskMarkProperty);
		const auto topLeft = layout->blockBoundingRect(block).topLeft();
		if((mark != '~' && mark != '-') || !block.layout()->lineCount())
		{
			continue;
		}
		const QFont font = block.charFormat().font();
		if(!lastFont || *lastFont != font)
		{
			lastFont = font;
			checkboxMetrics = checkboxMetricsFor(font);
		}
		if(checkboxMetrics.interior.isEmpty())
		{
			continue;
		}
		const auto line = block.layout()->lineAt(0);
		const QRectF text = line.naturalTextRect();
		const qreal x = block.textDirection() == Qt::RightToLeft
		                    ? text.right() + checkboxMetrics.space
		                    : text.left() - checkboxMetrics.space - checkboxMetrics.advance;
#if QT_VERSION >= QT_VERSION_CHECK(6, 12, 0)
		const qreal baselineOffset = line.ascent() - checkboxMetrics.ascent;
#else
		constexpr qreal baselineOffset = 0.0;
#endif
		const QRectF box = checkboxMetrics.interior.translated(topLeft + QPointF(x, text.top() + baselineOffset));
		const QPointF origin = topLeft + QPointF(line.cursorToX(0), line.y());
		const auto snap = [this](qreal v) { return std::round(v * m_devicePixelRatio) / m_devicePixelRatio; };
		origins.append(origin);
		decorations.append(QVariantMap{
			{u"position"_s, block.position()},
			{u"state"_s, mark == '~' ? u"in_progress"_s : u"cancelled"_s},
			{u"dx"_s, snap(box.left()) - origin.x()}, {u"dy"_s, snap(box.top()) - origin.y()},
			{u"width"_s, snap(box.right()) - snap(box.left())}, {u"height"_s, snap(box.bottom()) - snap(box.top())},
		});
	}
	if(origins != m_taskOrigins || decorations != m_taskDecorations)
	{
		m_taskOrigins = std::move(origins);
		m_taskDecorations = std::move(decorations);
		emit taskDecorationsChanged();
	}

	QList<QPointF> codeOrigins;
	for(const auto& span : std::as_const(m_code))
	{
		const auto block = span.cursor.block();
		const auto topLeft = layout->blockBoundingRect(block).topLeft();
		const auto line = block.layout()->lineCount() ? block.layout()->lineAt(0) : QTextLine();
		codeOrigins.append(line.isValid() ? topLeft + QPointF(line.cursorToX(0), line.y()) : topLeft);
	}
	const QVariantList blocks = codeBlocks();
	if(blocks != m_publishedCode || codeOrigins != m_codeOrigins)
	{
		m_publishedCode = blocks;
		m_codeOrigins = std::move(codeOrigins);
		emit codeBlocksChanged();
	}
}

refgui::session::MarkdownStyle MarkdownDocument::currentStyle() const
{
	return {m_monoFamily, m_linkColor, m_codeBackground, m_quoteColor, m_markBackground, true};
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
