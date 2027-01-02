#pragma once

#include <QByteArray>
#include <QImage>
#include <QSize>
#include <QSizeF>
#include <QString>

#include <QThread>

#include <condition_variable>
#include <deque>
#include <functional>
#include <memory>
#include <mutex>
#include <optional>

class QPainter;
class QRectF;
class QSvgRenderer;

namespace refgui::mermaid
{

struct MermaidTheme
{
	QString bg;
	QString fg;
	QString line;
	QString accent;
	QString muted;
	QString surface;
	QString surfaceAlt;
	QString border;
	QString error;
	QString fontFamily;
	QString fontFamilyMono;

	QString cacheKey() const;
};

struct MermaidRenderResult
{
	bool ok = false;
	QByteArray svg;
	QSizeF logicalSize;
	QString error;
};

enum class DiagramKind
{
	Mermaid,
	StaticSvg,
};

// Loads sanitized static SVG bytes with animations disabled and, for StaticSvg, KeepAspectRatio.
bool loadStaticSvgRenderer(QSvgRenderer& renderer, const QByteArray& bytes, DiagramKind kind = DiagramKind::Mermaid);

// Rewrites pele's CSS-variable/color-mix SVG output into standalone SVG attributes
// compatible with QSvgRenderer and embeds a solid theme backdrop rectangle.
QByteArray postProcessSvg(const QString& rawSvg, const MermaidTheme& theme);

// Structurally validates and re-serializes a post-processed Mermaid SVG into a safe
// standalone static SVG (no DTD/entities, scripts, event handlers, external references,
// animations, foreignObject, unknown namespaces, or arbitrary CSS).
std::optional<QByteArray> safeMermaidExport(const QByteArray& processed);

// Rasterizes a post-processed SVG to an ARGB32 premultiplied image at `dpr`,
// bounded by MaxRasterDim on each edge.
QImage rasterizeMermaidSvg(const QByteArray& svg,
                           const QSizeF& logicalSize,
                           qreal dpr,
                           const QSize& requestedSize,
                           QString* errorOut = nullptr,
                           DiagramKind kind = DiagramKind::Mermaid);
// Parsed SVG document backed by QSvgRenderer for viewport-resolution vector painting.
class MermaidSvgDocument
{
public:
	MermaidSvgDocument();
	~MermaidSvgDocument();

	MermaidSvgDocument(MermaidSvgDocument&&) noexcept;
	MermaidSvgDocument& operator=(MermaidSvgDocument&&) noexcept;

	MermaidSvgDocument(const MermaidSvgDocument&) = delete;
	MermaidSvgDocument& operator=(const MermaidSvgDocument&) = delete;

	bool load(const QByteArray& svg, const QSizeF& logicalSize, DiagramKind kind = DiagramKind::Mermaid);
	void clear();

	bool isValid() const;
	QSizeF logicalSize() const;
	void render(QPainter* painter, const QRectF& targetRect) const;

private:
	std::unique_ptr<QSvgRenderer> m_renderer;
	QSizeF m_logicalSize;
};

// Thread-safe Mermaid diagram renderer backed by a lazily created QJSEngine
// running on a dedicated worker thread that tears down after idle timeout.
class MermaidRenderer
{
public:
	static constexpr int DefaultIdleTimeoutMs = 60'000;

	MermaidRenderer();
	~MermaidRenderer();

	MermaidRenderer(const MermaidRenderer&) = delete;
	MermaidRenderer& operator=(const MermaidRenderer&) = delete;

	bool isAvailable() const;
	bool isEngineActive() const;
	void setIdleTimeoutMs(int ms);
	int idleTimeoutMs() const;

	void shutdown();

	MermaidRenderResult renderSync(const QString& source, const MermaidTheme& theme);
	void renderAsync(const QString& source,
	                 const MermaidTheme& theme,
	                 std::function<void(MermaidRenderResult)> onDone,
	                 DiagramKind kind = DiagramKind::Mermaid);

private:
	struct Task
	{
		QString source;
		MermaidTheme theme;
		std::function<void(MermaidRenderResult)> onDone;
		DiagramKind kind = DiagramKind::Mermaid;
	};
	void workerLoop();

	mutable std::mutex m_mutex;
	std::condition_variable m_cv;
	std::deque<Task> m_queue;
	std::unique_ptr<QThread> m_worker;
	int m_idleTimeoutMs = DefaultIdleTimeoutMs;
	bool m_stopping = false;
	bool m_workerRunning = false;
	bool m_engineActive = false;
};

} // namespace refgui::mermaid
