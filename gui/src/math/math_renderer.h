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

class QJSEngine;

namespace refgui::math
{

struct MathRenderResult
{
	bool ok = false;
	QByteArray svg;
	QSizeF logicalSize;
	QString error;
};

// Rewrites MathJax SVG output into standalone SVG compatible with QSvgRenderer:
// resolves currentColor against fgColorHex, ensures SVG/xlink namespaces, converts
// viewBox/ex sizing to explicit px width/height, and cleans unsupported attributes.
QByteArray postProcessMathSvg(const QString& rawSvg, const QString& fgColorHex, qreal fontSizePx, QSizeF* logicalSizeOut = nullptr, bool centerMathAxis = false);

// Rasterizes a post-processed math SVG to an ARGB32 premultiplied image at `dpr`,
// bounded by MaxRasterDim on each edge.
QImage rasterizeMathSvg(const QByteArray& svg, const QSizeF& logicalSize, qreal dpr, const QSize& requestedSize, QString* errorOut = nullptr);

// Thread-safe LaTeX math renderer backed by a lazily created QJSEngine
// running on a dedicated worker thread that tears down after idle timeout.
class MathRenderer
{
public:
	static constexpr int DefaultIdleTimeoutMs = 60'000;

	MathRenderer();
	~MathRenderer();

	MathRenderer(const MathRenderer&) = delete;
	MathRenderer& operator=(const MathRenderer&) = delete;

	bool isAvailable() const;
	bool isEngineActive() const;
	void setIdleTimeoutMs(int ms);
	int idleTimeoutMs() const;

	void shutdown();

	MathRenderResult renderSync(const QString& tex, const QString& fgColorHex, qreal fontSizePx, bool display = true);
	void renderAsync(const QString& tex, const QString& fgColorHex, qreal fontSizePx, bool display, std::function<void(MathRenderResult)> onDone);

private:
	struct Task
	{
		QString tex;
		QString fgColorHex;
		qreal fontSizePx = 16.0;
		bool display = true;
		std::function<void(MathRenderResult)> onDone;
	};

	void workerLoop();

	mutable std::mutex m_mutex;
	std::condition_variable m_cv;
	std::deque<Task> m_queue;
	std::unique_ptr<QThread> m_worker;
	int m_idleTimeoutMs = DefaultIdleTimeoutMs;
	QJSEngine* m_activeEngine = nullptr;
	bool m_stopping = false;
	bool m_workerRunning = false;
	bool m_engineActive = false;
};

} // namespace refgui::math
