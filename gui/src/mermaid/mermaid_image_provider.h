#pragma once

#include "mermaid/mermaid_renderer.h"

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
#include <QVariantMap>

#include <mutex>
#include <optional>

namespace refgui::mermaid
{

// Owns the MermaidRenderer, bounded SVG/error caches, and pending diagram specs.
// Exposed to QML as `Mermaid` and queried by MermaidImageProvider.
// Must outlive the QQmlApplicationEngine that owns MermaidImageProvider.
class MermaidService : public QObject
{
	Q_OBJECT
	Q_PROPERTY(bool available READ isAvailable CONSTANT)

public:
	static constexpr int MaxCachedDiagrams = 64;
	static constexpr int MaxPendingSpecs = 256;
	static constexpr qsizetype KeyHexLength = 32;

	struct CachedEntry
	{
		bool ok = false;
		QByteArray svg;
		QSizeF logicalSize;
		QString error;
	};

	struct DiagramSpec
	{
		QString source;
		MermaidTheme theme;
	};

	explicit MermaidService(QObject* parent = nullptr);
	~MermaidService() override;

	bool isAvailable() const;
	qreal devicePixelRatio() const;
	MermaidRenderer& renderer();

	Q_INVOKABLE QString urlFor(const QString& source, const QVariantMap& themeColors, qreal dpr = 0.0);
	Q_INVOKABLE QString errorFor(const QString& url) const;

	static QString keyForUrl(const QString& url);
	static QString completeMermaidPrefix(QStringView source);

	std::optional<CachedEntry> lookupCached(const QString& key) const;
	std::optional<CachedEntry> lookupCachedByUrl(const QString& url) const;
	void requestRender(const QString& key);
	void requestRenderByUrl(const QString& url);
	void recordError(const QString& key, const QString& error);
	Q_INVOKABLE void requestTrial(QObject* owner, const QString& source, const QVariantMap& themeColors, qreal dpr);

signals:
	void diagramFailed(const QString& url, const QString& error);
	void diagramFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& error);
	void trialFinished(QObject* owner, const QString& url, bool ok);

private:
	struct TrialRequest
	{
		QString source;
		QVariantMap themeColors;
		qreal dpr = 0.0;
	};
	struct TrialSlot
	{
		QString inFlightKey;
		QString inFlightUrl;
		std::optional<TrialRequest> pending;
	};

	void startRender(const QString& key, bool trialOnly);
	void completeRender(const QString& key, MermaidRenderResult result);

	MermaidRenderer m_renderer;
	qreal m_devicePixelRatio = 1.0;

	mutable std::mutex m_mutex;
	mutable QCache<QString, CachedEntry> m_cache;
	QCache<QString, DiagramSpec> m_specs;
	mutable QCache<QString, QString> m_errors;
	QSet<QString> m_inFlight;
	QHash<QObject*, TrialSlot> m_trials;
	QSet<QString> m_trialOnlyKeys;
};

// Serves "image://mermaid/<hash>" asynchronously via MermaidService.
class MermaidImageProvider : public QQuickAsyncImageProvider
{
public:
	explicit MermaidImageProvider(MermaidService* service);
	~MermaidImageProvider() override;

	QQuickImageResponse* requestImageResponse(const QString& id, const QSize& requestedSize) override;

private:
	QPointer<MermaidService> m_service;
	qreal m_devicePixelRatio = 1.0;
};

} // namespace refgui::mermaid
