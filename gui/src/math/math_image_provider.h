#pragma once

#include "math/math_renderer.h"

#include <QByteArray>
#include <QCache>
#include <QHash>
#include <QObject>
#include <QPointer>
#include <QQuickAsyncImageProvider>
#include <QSet>
#include <QSizeF>
#include <QString>
#include <QStringView>

#include <mutex>
#include <optional>

namespace refgui::math
{

// Owns MathRenderer, byte-bounded SVG/error caches, and pending formula specs.
// Exposed to QML as `MathRenderer` and queried by MathImageProvider.
// Must outlive the QQmlApplicationEngine that owns MathImageProvider.
class MathService : public QObject
{
	Q_OBJECT
	Q_PROPERTY(bool available READ isAvailable CONSTANT)

public:
	static constexpr qsizetype MaxCachedBytes = 4 * 1024 * 1024;
	static constexpr int MaxPendingSpecs = 256;
	static constexpr qsizetype KeyHexLength = 32;

	struct CachedEntry
	{
		bool ok = false;
		QByteArray svg;
		QSizeF logicalSize;
		QString error;
	};

	struct FormulaSpec
	{
		QString tex;
		QString fgColorHex;
		qreal fontSizePx = 16.0;
		bool display = true;
	};

	explicit MathService(QObject* parent = nullptr);
	~MathService() override;

	bool isAvailable() const;
	qreal devicePixelRatio() const;
	MathRenderer& renderer();

	Q_INVOKABLE QString urlFor(const QString& tex, const QString& fgColor, qreal fontSizePx, bool display = true, qreal dpr = 0.0);
	Q_INVOKABLE QString errorFor(const QString& url) const;

	QString keyFor(const QString& tex, const QString& fgColor, qreal fontSizePx, bool display = true);

	static QString keyForUrl(const QString& url);
	static bool hasBalancedMathBraces(QStringView tex);

	std::optional<CachedEntry> lookupCached(const QString& key) const;
	std::optional<CachedEntry> lookupCachedByUrl(const QString& url) const;
	void requestRender(const QString& key);
	void requestRenderByUrl(const QString& url);
	void recordError(const QString& key, const QString& error);
	Q_INVOKABLE void requestTrial(QObject* owner, const QString& tex, const QString& fgColor, qreal fontSizePx, qreal dpr);

signals:
	void formulaFailed(const QString& url, const QString& error);
	void formulaFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& error);
	void trialFinished(QObject* owner, const QString& url, bool ok);

private:
	struct TrialRequest
	{
		QString tex;
		QString fgColor;
		qreal fontSizePx = 16.0;
		qreal dpr = 0.0;
	};
	struct TrialSlot
	{
		QString inFlightKey;
		QString inFlightUrl;
		std::optional<TrialRequest> pending;
	};

	void startRender(const QString& key, bool trialOnly);
	void completeRender(const QString& key, MathRenderResult result);

	MathRenderer m_renderer;
	qreal m_devicePixelRatio = 1.0;

	mutable std::mutex m_mutex;
	mutable QCache<QString, CachedEntry> m_cache;
	QCache<QString, FormulaSpec> m_specs;
	mutable QCache<QString, QString> m_errors;
	QSet<QString> m_inFlight;
	QHash<QObject*, TrialSlot> m_trials;
	QSet<QString> m_trialOnlyKeys;
};

// Serves "image://math/<hash>" asynchronously via MathService.
class MathImageProvider : public QQuickAsyncImageProvider
{
public:
	explicit MathImageProvider(MathService* service);
	~MathImageProvider() override;

	QQuickImageResponse* requestImageResponse(const QString& id, const QSize& requestedSize) override;

private:
	QPointer<MathService> m_service;
	qreal m_devicePixelRatio = 1.0;
};

} // namespace refgui::math
