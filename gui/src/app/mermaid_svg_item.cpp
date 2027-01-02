#include "mermaid_svg_item.h"

#include <QGuiApplication>
#include <QPainter>
#include <QPointF>
#include <QQuickWindow>
#include <QRectF>

#include <algorithm>
#include <cmath>
#include <optional>
#include <utility>

namespace
{

constexpr int RerenderDebounceMs = 60;
constexpr qint64 RerenderThrottleMs = 140;
constexpr int MaxSnapshotDim = 4096;

} // namespace

MermaidSvgItem::MermaidSvgItem(QQuickItem* parent)
	: QQuickPaintedItem(parent)
{
	setOpaquePainting(false);
	setAntialiasing(true);
	setMipmap(false);

	m_rerenderTimer.setSingleShot(true);
	m_rerenderTimer.setInterval(RerenderDebounceMs);
	connect(&m_rerenderTimer, &QTimer::timeout, this, &MermaidSvgItem::onRerenderTimeout);
}

MermaidSvgItem::~MermaidSvgItem()
{
	m_rerenderTimer.stop();
	disconnectService();
	m_document.clear();
	m_snapshot = QImage();
}

QObject* MermaidSvgItem::service() const
{
	return m_service.data();
}

void MermaidSvgItem::setService(QObject* service)
{
	auto* typedService = qobject_cast<refgui::mermaid::MermaidService*>(service);
	if(m_service.data() == typedService)
	{
		return;
	}
	m_service = typedService;
	emit serviceChanged();
	reloadDocument();
}

QString MermaidSvgItem::sourceUrl() const
{
	return m_sourceUrl;
}

void MermaidSvgItem::setSourceUrl(const QString& sourceUrl)
{
	if(m_sourceUrl == sourceUrl)
	{
		return;
	}
	m_sourceUrl = sourceUrl;
	emit sourceUrlChanged();
	reloadDocument();
}

qreal MermaidSvgItem::zoom() const
{
	return m_zoom;
}

void MermaidSvgItem::setZoom(qreal zoom)
{
	if(!std::isfinite(zoom) || zoom <= 0.0 || qFuzzyCompare(m_zoom + 1.0, zoom + 1.0))
	{
		return;
	}
	m_zoom = zoom;
	emit zoomChanged();
	scheduleTransformOrRerender();
}

qreal MermaidSvgItem::panX() const
{
	return m_panX;
}

void MermaidSvgItem::setPanX(qreal panX)
{
	if(!std::isfinite(panX) || qFuzzyCompare(m_panX + 1.0, panX + 1.0))
	{
		return;
	}
	m_panX = panX;
	emit panXChanged();
	scheduleTransformOrRerender();
}

qreal MermaidSvgItem::panY() const
{
	return m_panY;
}

void MermaidSvgItem::setPanY(qreal panY)
{
	if(!std::isfinite(panY) || qFuzzyCompare(m_panY + 1.0, panY + 1.0))
	{
		return;
	}
	m_panY = panY;
	emit panYChanged();
	scheduleTransformOrRerender();
}

qreal MermaidSvgItem::fitMarginX() const
{
	return m_fitMarginX;
}

void MermaidSvgItem::setFitMarginX(qreal margin)
{
	if(!std::isfinite(margin) || margin < 0.0 || qFuzzyCompare(m_fitMarginX + 1.0, margin + 1.0))
	{
		return;
	}
	m_fitMarginX = margin;
	handleFitMarginChanged();
}

qreal MermaidSvgItem::fitTopMargin() const
{
	return m_fitTopMargin;
}

void MermaidSvgItem::setFitTopMargin(qreal margin)
{
	if(!std::isfinite(margin) || margin < 0.0 || qFuzzyCompare(m_fitTopMargin + 1.0, margin + 1.0))
	{
		return;
	}
	m_fitTopMargin = margin;
	handleFitMarginChanged();
}

qreal MermaidSvgItem::fitBottomMargin() const
{
	return m_fitBottomMargin;
}

void MermaidSvgItem::setFitBottomMargin(qreal margin)
{
	if(!std::isfinite(margin) || margin < 0.0 || qFuzzyCompare(m_fitBottomMargin + 1.0, margin + 1.0))
	{
		return;
	}
	m_fitBottomMargin = margin;
	handleFitMarginChanged();
}

qreal MermaidSvgItem::logicalWidth() const
{
	return m_document.isValid() ? m_document.logicalSize().width() : 0.0;
}

qreal MermaidSvgItem::logicalHeight() const
{
	return m_document.isValid() ? m_document.logicalSize().height() : 0.0;
}

qreal MermaidSvgItem::baseWidth() const
{
	return m_baseWidth;
}

qreal MermaidSvgItem::baseHeight() const
{
	return m_baseHeight;
}

bool MermaidSvgItem::isReady() const
{
	return m_document.isValid();
}

int MermaidSvgItem::rasterGeneration() const
{
	return m_rasterGeneration;
}

void MermaidSvgItem::paint(QPainter* painter)
{
	if(painter == nullptr || !m_document.isValid() || width() <= 0.0 || height() <= 0.0 || m_snapshot.isNull())
	{
		return;
	}

	const QSizeF viewportSize(width(), height());
	const QPointF center = diagramCenterFor(viewportSize);
	const bool exactMatch = m_snapViewportSize == viewportSize
		&& qFuzzyCompare(center.x() + 1.0, m_snapCenter.x() + 1.0)
		&& qFuzzyCompare(center.y() + 1.0, m_snapCenter.y() + 1.0)
		&& qFuzzyCompare(m_zoom + 1.0, m_snapZoom + 1.0)
		&& qFuzzyCompare(m_panX + 1.0, m_snapPanX + 1.0)
		&& qFuzzyCompare(m_panY + 1.0, m_snapPanY + 1.0);
	if(exactMatch)
	{
		painter->drawImage(QPointF(0.0, 0.0), m_snapshot);
		return;
	}

	const QPointF snapCenter = m_snapViewportSize.isValid() ? m_snapCenter : center;
	const qreal ratio = m_snapZoom > 0.0 ? (m_zoom / m_snapZoom) : 1.0;
	painter->save();
	painter->setRenderHint(QPainter::SmoothPixmapTransform, true);
	painter->translate(center.x() + m_panX, center.y() + m_panY);
	painter->scale(ratio, ratio);
	painter->translate(-(snapCenter.x() + m_snapPanX), -(snapCenter.y() + m_snapPanY));
	painter->drawImage(QPointF(0.0, 0.0), m_snapshot);
	painter->restore();
}

void MermaidSvgItem::geometryChange(const QRectF& newGeometry, const QRectF& oldGeometry)
{
	QQuickPaintedItem::geometryChange(newGeometry, oldGeometry);
	if(newGeometry.size() == oldGeometry.size())
	{
		return;
	}
	updateLayoutMetrics();
	if(m_document.isValid() && newGeometry.width() > 0.0 && newGeometry.height() > 0.0)
	{
		m_rerenderTimer.stop();
		m_gestureThrottleTimer.invalidate();
		m_snapshotDirty = true;
		polish();
		update();
	}
}

void MermaidSvgItem::itemChange(ItemChange change, const ItemChangeData& value)
{
	QQuickPaintedItem::itemChange(change, value);
	if(!m_document.isValid() || width() <= 0.0 || height() <= 0.0)
	{
		return;
	}
	if(change == ItemDevicePixelRatioHasChanged || change == ItemSceneChange)
	{
		m_snapshotDirty = true;
		polish();
		update();
	}
	else if(change == ItemVisibleHasChanged && value.boolValue)
	{
		polish();
		update();
	}
}

void MermaidSvgItem::updatePolish()
{
	QQuickPaintedItem::updatePolish();
	if(!m_document.isValid() || width() <= 0.0 || height() <= 0.0)
	{
		return;
	}

	const QSizeF viewportSize(width(), height());
	const qreal dpr = currentDevicePixelRatio();
	const bool sizeMismatch = m_snapViewportSize != viewportSize;
	const bool dprMismatch = !qFuzzyCompare(m_snapDpr + 1.0, dpr + 1.0);
	if(m_snapshot.isNull() || m_snapshotDirty || sizeMismatch || dprMismatch)
	{
		if(rasterizeSnapshot(viewportSize, dpr))
		{
			++m_rasterGeneration;
			emit rasterGenerationChanged();
			update();
		}
	}
}

void MermaidSvgItem::onDiagramFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& /*error*/)
{
	if(key != m_activeKey)
	{
		return;
	}
	disconnectService();

	const auto kind = refgui::mermaid::MermaidService::kindForKey(m_activeKey);
	m_snapshot = QImage();
	if(ok && m_document.load(svg, logicalSize, kind))
	{
		m_snapshotDirty = true;
		updateLayoutMetrics();
		emit documentChanged();
		polish();
		update();
		return;
	}

	if(ok && m_service)
	{
		m_service->recordError(m_activeKey, kind == refgui::mermaid::DiagramKind::StaticSvg
			? QStringLiteral("SVG preview unavailable")
			: QStringLiteral("Failed to render diagram"));
	}
	m_document.clear();
	m_snapshotDirty = false;
	updateLayoutMetrics();
	emit documentChanged();
	update();
	emit loadFailed();
}

void MermaidSvgItem::onRerenderTimeout()
{
	m_gestureThrottleTimer.invalidate();
	if(!m_document.isValid() || width() <= 0.0 || height() <= 0.0)
	{
		return;
	}
	m_snapshotDirty = true;
	polish();
	update();
}

void MermaidSvgItem::disconnectService()
{
	if(m_serviceConnection)
	{
		disconnect(m_serviceConnection);
		m_serviceConnection = {};
	}
}

void MermaidSvgItem::reloadDocument()
{
	m_rerenderTimer.stop();
	m_gestureThrottleTimer.invalidate();
	disconnectService();

	m_activeKey = refgui::mermaid::MermaidService::keyForUrl(m_sourceUrl);
	m_snapshot = QImage();
	m_snapshotDirty = false;
	m_snapZoom = 1.0;
	m_snapPanX = 0.0;
	m_snapPanY = 0.0;
	m_snapViewportSize = {};
	m_snapCenter = {};
	m_snapDpr = 1.0;

	if(!m_service || m_activeKey.isEmpty())
	{
		m_document.clear();
		updateLayoutMetrics();
		emit documentChanged();
		update();
		return;
	}

	if(const std::optional<refgui::mermaid::MermaidService::CachedEntry> cached = m_service->lookupCachedByUrl(m_sourceUrl))
	{
		const auto kind = refgui::mermaid::MermaidService::kindForKey(m_activeKey);
		if(cached->ok && m_document.load(cached->svg, cached->logicalSize, kind))
		{
			m_snapshotDirty = true;
			updateLayoutMetrics();
			emit documentChanged();
			polish();
			update();
			return;
		}
		if(cached->ok)
		{
			m_service->recordError(m_activeKey, kind == refgui::mermaid::DiagramKind::StaticSvg
				? QStringLiteral("SVG preview unavailable")
				: QStringLiteral("Failed to render diagram"));
		}
		m_document.clear();
		updateLayoutMetrics();
		emit documentChanged();
		update();
		emit loadFailed();
		return;
	}
	m_document.clear();
	updateLayoutMetrics();
	emit documentChanged();
	update();

	m_serviceConnection = connect(m_service, &refgui::mermaid::MermaidService::diagramFinished,
	                              this, &MermaidSvgItem::onDiagramFinished);
	m_service->requestRenderByUrl(m_sourceUrl);
}

QSizeF MermaidSvgItem::fitSizeFor(const QSizeF& viewportSize) const
{
	return QSizeF(
		std::max<qreal>(1.0, viewportSize.width() - 2.0 * m_fitMarginX),
		std::max<qreal>(1.0, viewportSize.height() - m_fitTopMargin - m_fitBottomMargin));
}

QPointF MermaidSvgItem::diagramCenterFor(const QSizeF& viewportSize) const
{
	const QSizeF fit = fitSizeFor(viewportSize);
	return QPointF(viewportSize.width() / 2.0, m_fitTopMargin + fit.height() / 2.0);
}

void MermaidSvgItem::handleFitMarginChanged()
{
	emit fitMarginsChanged();
	updateLayoutMetrics();
	if(m_document.isValid() && width() > 0.0 && height() > 0.0)
	{
		m_rerenderTimer.stop();
		m_gestureThrottleTimer.invalidate();
		m_snapshotDirty = true;
		polish();
		update();
	}
}

void MermaidSvgItem::updateLayoutMetrics()
{
	qreal nextBaseWidth = 0.0;
	qreal nextBaseHeight = 0.0;
	if(m_document.isValid() && width() > 0.0 && height() > 0.0)
	{
		const QSizeF logical = m_document.logicalSize();
		const qreal lw = logical.width();
		const qreal lh = logical.height();
		if(lw > 0.0 && lh > 0.0)
		{
			const QSizeF fit = fitSizeFor(QSizeF(width(), height()));
			const qreal scale1x = std::min({1.0, fit.width() / lw, fit.height() / lh});
			nextBaseWidth = lw * scale1x;
			nextBaseHeight = lh * scale1x;
		}
	}

	if(qFuzzyCompare(m_baseWidth + 1.0, nextBaseWidth + 1.0)
	   && qFuzzyCompare(m_baseHeight + 1.0, nextBaseHeight + 1.0))
	{
		return;
	}
	m_baseWidth = nextBaseWidth;
	m_baseHeight = nextBaseHeight;
	emit layoutMetricsChanged();
}

void MermaidSvgItem::scheduleTransformOrRerender()
{
	if(!m_document.isValid() || width() <= 0.0 || height() <= 0.0)
	{
		return;
	}
	if(m_snapshot.isNull() || m_snapshotDirty)
	{
		polish();
		update();
		return;
	}

	if(!m_rerenderTimer.isActive())
	{
		m_gestureThrottleTimer.restart();
		m_rerenderTimer.start();
		update();
		return;
	}

	if(m_gestureThrottleTimer.isValid() && m_gestureThrottleTimer.elapsed() >= RerenderThrottleMs)
	{
		m_rerenderTimer.stop();
		m_gestureThrottleTimer.invalidate();
		m_snapshotDirty = true;
		polish();
		update();
		return;
	}

	m_rerenderTimer.start();
	update();
}

qreal MermaidSvgItem::currentDevicePixelRatio() const
{
	qreal dpr = 1.0;
	if(window() != nullptr)
	{
		dpr = window()->effectiveDevicePixelRatio();
	}
	else if(qGuiApp != nullptr)
	{
		dpr = qGuiApp->devicePixelRatio();
	}
	return (std::isfinite(dpr) && dpr > 0.0) ? dpr : 1.0;
}

bool MermaidSvgItem::rasterizeSnapshot(const QSizeF& viewportSize, qreal dpr)
{
	if(!m_document.isValid() || viewportSize.width() <= 0.0 || viewportSize.height() <= 0.0)
	{
		return false;
	}

	const qreal safeDpr = (std::isfinite(dpr) && dpr > 0.0) ? dpr : 1.0;
	const qreal rawW = viewportSize.width() * safeDpr;
	const qreal rawH = viewportSize.height() * safeDpr;
	if(!std::isfinite(rawW) || !std::isfinite(rawH))
	{
		return false;
	}
	const int pixelW = std::clamp(static_cast<int>(std::lround(std::min<qreal>(rawW, MaxSnapshotDim))), 1, MaxSnapshotDim);
	const int pixelH = std::clamp(static_cast<int>(std::lround(std::min<qreal>(rawH, MaxSnapshotDim))), 1, MaxSnapshotDim);

	const QSize targetPixelSize(pixelW, pixelH);
	if(m_snapshot.isNull()
	   || m_snapshot.format() != QImage::Format_ARGB32_Premultiplied
	   || m_snapshot.size() != targetPixelSize
	   || !m_snapshot.isDetached())
	{
		QImage fresh(pixelW, pixelH, QImage::Format_ARGB32_Premultiplied);
		if(fresh.isNull())
		{
			return false;
		}
		m_snapshot = std::move(fresh);
	}
	m_snapshot.setDevicePixelRatio(safeDpr);
	m_snapshot.fill(Qt::transparent);

	const QPointF center = diagramCenterFor(viewportSize);
	const qreal targetW = m_baseWidth * m_zoom;
	const qreal targetH = m_baseHeight * m_zoom;
	const QRectF targetRect(
		center.x() - targetW / 2.0 + m_panX,
		center.y() - targetH / 2.0 + m_panY,
		targetW,
		targetH);

	{
		QPainter snapPainter(&m_snapshot);
		m_document.render(&snapPainter, targetRect);
	}
	m_snapZoom = m_zoom;
	m_snapPanX = m_panX;
	m_snapPanY = m_panY;
	m_snapViewportSize = viewportSize;
	m_snapCenter = center;
	m_snapDpr = safeDpr;
	m_snapshotDirty = false;
	return true;
}
