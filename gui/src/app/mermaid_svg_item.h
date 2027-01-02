#pragma once

#include "mermaid/mermaid_image_provider.h"
#include "mermaid/mermaid_renderer.h"

#include <QElapsedTimer>
#include <QImage>
#include <QMetaObject>
#include <QPointer>
#include <QPointF>
#include <QQuickPaintedItem>
#include <QSizeF>
#include <QString>
#include <QTimer>
#include <QtQmlIntegration>

class QPainter;
class QRectF;

// Renders an SVG Mermaid diagram into a viewport-sized snapshot at current zoom/pan/DPR.
// Gesture updates transform the cached snapshot immediately, then re-rasterize crisp vectors on settle.
class MermaidSvgItem : public QQuickPaintedItem
{
	Q_OBJECT
	QML_ELEMENT
	Q_PROPERTY(QObject* service READ service WRITE setService NOTIFY serviceChanged FINAL)
	Q_PROPERTY(QString sourceUrl READ sourceUrl WRITE setSourceUrl NOTIFY sourceUrlChanged FINAL)
	Q_PROPERTY(qreal zoom READ zoom WRITE setZoom NOTIFY zoomChanged FINAL)
	Q_PROPERTY(qreal panX READ panX WRITE setPanX NOTIFY panXChanged FINAL)
	Q_PROPERTY(qreal panY READ panY WRITE setPanY NOTIFY panYChanged FINAL)
	Q_PROPERTY(qreal fitMarginX READ fitMarginX WRITE setFitMarginX NOTIFY fitMarginsChanged FINAL)
	Q_PROPERTY(qreal fitTopMargin READ fitTopMargin WRITE setFitTopMargin NOTIFY fitMarginsChanged FINAL)
	Q_PROPERTY(qreal fitBottomMargin READ fitBottomMargin WRITE setFitBottomMargin NOTIFY fitMarginsChanged FINAL)
	Q_PROPERTY(qreal logicalWidth READ logicalWidth NOTIFY documentChanged FINAL)
	Q_PROPERTY(qreal logicalHeight READ logicalHeight NOTIFY documentChanged FINAL)
	Q_PROPERTY(qreal baseWidth READ baseWidth NOTIFY layoutMetricsChanged FINAL)
	Q_PROPERTY(qreal baseHeight READ baseHeight NOTIFY layoutMetricsChanged FINAL)
	Q_PROPERTY(bool ready READ isReady NOTIFY documentChanged FINAL)
	Q_PROPERTY(int rasterGeneration READ rasterGeneration NOTIFY rasterGenerationChanged FINAL)

public:
	explicit MermaidSvgItem(QQuickItem* parent = nullptr);
	~MermaidSvgItem() override;

	QObject* service() const;
	void setService(QObject* service);

	QString sourceUrl() const;
	void setSourceUrl(const QString& sourceUrl);

	qreal zoom() const;
	void setZoom(qreal zoom);

	qreal panX() const;
	void setPanX(qreal panX);

	qreal panY() const;
	void setPanY(qreal panY);

	qreal fitMarginX() const;
	void setFitMarginX(qreal margin);
	qreal fitTopMargin() const;
	void setFitTopMargin(qreal margin);
	qreal fitBottomMargin() const;
	void setFitBottomMargin(qreal margin);

	qreal logicalWidth() const;
	qreal logicalHeight() const;
	qreal baseWidth() const;
	qreal baseHeight() const;
	bool isReady() const;
	int rasterGeneration() const;

	void paint(QPainter* painter) override;

signals:
	void serviceChanged();
	void sourceUrlChanged();
	void zoomChanged();
	void panXChanged();
	void panYChanged();
	void fitMarginsChanged();
	void documentChanged();
	void layoutMetricsChanged();
	void rasterGenerationChanged();
	void loadFailed();
protected:
	void geometryChange(const QRectF& newGeometry, const QRectF& oldGeometry) override;
	void itemChange(ItemChange change, const ItemChangeData& value) override;
	void updatePolish() override;

private slots:
	void onDiagramFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& error);
	void onRerenderTimeout();

private:
	void disconnectService();
	void reloadDocument();
	void updateLayoutMetrics();
	QSizeF fitSizeFor(const QSizeF& viewportSize) const;
	QPointF diagramCenterFor(const QSizeF& viewportSize) const;
	void handleFitMarginChanged();
	void scheduleTransformOrRerender();
	qreal currentDevicePixelRatio() const;
	bool rasterizeSnapshot(const QSizeF& viewportSize, qreal dpr);

	QPointer<refgui::mermaid::MermaidService> m_service;
	QMetaObject::Connection m_serviceConnection;
	QString m_sourceUrl;
	QString m_activeKey;

	refgui::mermaid::MermaidSvgDocument m_document;
	qreal m_zoom = 1.0;
	qreal m_panX = 0.0;
	qreal m_panY = 0.0;
	qreal m_fitMarginX = 0.0;
	qreal m_fitTopMargin = 0.0;
	qreal m_fitBottomMargin = 0.0;
	qreal m_baseWidth = 0.0;
	qreal m_baseHeight = 0.0;

	QImage m_snapshot;
	qreal m_snapZoom = 1.0;
	qreal m_snapPanX = 0.0;
	qreal m_snapPanY = 0.0;
	QSizeF m_snapViewportSize;
	QPointF m_snapCenter;
	qreal m_snapDpr = 1.0;
	bool m_snapshotDirty = false;
	int m_rasterGeneration = 0;

	QTimer m_rerenderTimer;
	QElapsedTimer m_gestureThrottleTimer;
};
