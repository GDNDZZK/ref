#include "math/math_renderer.h"

#include <QFile>
#include <QJSEngine>
#include <QJSValue>
#include <QPainter>
#include <QRegularExpression>
#include <QStringList>
#include <QStringView>
#include <QSvgRenderer>
#include <QXmlStreamReader>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <future>
#include <memory>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::math
{

namespace
{

constexpr double DefaultFontSizePx = 16.0;
constexpr double MinFontSizePx = 1.0;
constexpr double MaxFontSizePx = 256.0;
constexpr double MathJaxUnitsPerEm = 1000.0;
constexpr double MathJaxExPerEm = 0.442;
constexpr double MathJaxAxisY = -250.0;
constexpr int MaxRasterDim = 4096;
constexpr int MinIdleTimeoutMs = 1;
constexpr int ViewBoxFieldCount = 4;
constexpr int ViewBoxMinXIndex = 0;
constexpr int ViewBoxMinYIndex = 1;
constexpr int ViewBoxWidthIndex = 2;
constexpr int ViewBoxHeightIndex = 3;
constexpr int SvgNumberPrecision = 8;
constexpr uint WorkerStackSizeBytes = 8u * 1024u * 1024u;

const QString DefaultFgColor = u"#1d1d1f"_s;
const QString SvgNamespace = u"http://www.w3.org/2000/svg"_s;
const QString XlinkNamespace = u"http://www.w3.org/1999/xlink"_s;
const QString BundleResourcePath = u":/math/mathjax-svg.global.js"_s;

struct EngineState
{
	std::unique_ptr<QJSEngine> engine;
	QJSValue renderFn;
	QString initError;
	bool initialized = false;

	void clear()
	{
		// QJSValue must be released before destroying the owning QJSEngine.
		renderFn = QJSValue();
		engine.reset();
		initError.clear();
		initialized = false;
	}

	~EngineState()
	{
		clear();
	}
};

struct SvgAttr
{
	QString name;
	QString value;
};

template<typename Callback>
QString replaceWith(const QString& input, const QRegularExpression& regex, Callback&& callback)
{
	QString out;
	out.reserve(input.size());
	qsizetype lastPos = 0;
	QRegularExpressionMatchIterator it = regex.globalMatch(input);
	while(it.hasNext())
	{
		const QRegularExpressionMatch match = it.next();
		out.append(QStringView(input).sliced(lastPos, match.capturedStart() - lastPos));
		out.append(callback(match));
		lastPos = match.capturedEnd();
	}
	out.append(QStringView(input).sliced(lastPos));
	return out;
}

QString escapeXmlAttr(const QString& value)
{
	QString escaped = value;
	escaped.replace(u'&', u"&amp;"_s);
	escaped.replace(u'"', u"&quot;"_s);
	escaped.replace(u'<', u"&lt;"_s);
	escaped.replace(u'>', u"&gt;"_s);
	return escaped;
}

QString cleanCssDeclarations(const QString& raw)
{
	static const QRegularExpression reMultiSemi(u";{2,}"_s);
	static const QRegularExpression reEdgeSemi(u"^;+|;+$"_s);
	QString cleaned = raw;
	cleaned.replace(reMultiSemi, u";"_s);
	cleaned.replace(reEdgeSemi, QString{});
	return cleaned.trimmed();
}

std::optional<double> parseFiniteDouble(QStringView raw)
{
	bool ok = false;
	const double val = raw.trimmed().toDouble(&ok);
	if(!ok || !std::isfinite(val))
	{
		return std::nullopt;
	}
	return val;
}

QList<SvgAttr> parseSvgAttributes(const QString& rawAttrs)
{
	static const QRegularExpression reAttr(uR"RE(([a-zA-Z_:][a-zA-Z0-9_.:-]*)\s*=\s*(?:"([^"]*)"|'([^']*)'))RE"_s);
	QList<SvgAttr> attrs;
	QRegularExpressionMatchIterator it = reAttr.globalMatch(rawAttrs);
	while(it.hasNext())
	{
		const QRegularExpressionMatch match = it.next();
		const QString name = match.captured(1);
		const QString value = !match.captured(2).isNull() ? match.captured(2) : match.captured(3);
		attrs.push_back(SvgAttr{name, value});
	}
	return attrs;
}

std::optional<QString> findAttr(const QList<SvgAttr>& attrs, QStringView name)
{
	for(const SvgAttr& attr : attrs)
	{
		if(attr.name.compare(name, Qt::CaseInsensitive) == 0)
		{
			return attr.value;
		}
	}
	return std::nullopt;
}

void setAttr(QList<SvgAttr>& attrs, const QString& name, const QString& value)
{
	for(SvgAttr& attr : attrs)
	{
		if(attr.name.compare(name, Qt::CaseInsensitive) == 0)
		{
			attr.value = value;
			return;
		}
	}
	attrs.push_back(SvgAttr{name, value});
}

void removeAttr(QList<SvgAttr>& attrs, QStringView name)
{
	attrs.removeIf([name](const SvgAttr& attr) {
		return attr.name.compare(name, Qt::CaseInsensitive) == 0;
	});
}

QString serializeAttrs(const QList<SvgAttr>& attrs)
{
	QString out;
	for(const SvgAttr& attr : attrs)
	{
		out += u" %1=\"%2\""_s.arg(attr.name, escapeXmlAttr(attr.value));
	}
	return out;
}

std::optional<QSizeF> parseViewBoxLogicalSize(const QString& viewBox, double fontSizePx)
{
	static const QRegularExpression reWhitespace(u"\\s+"_s);
	const QStringList parts = viewBox.trimmed().split(reWhitespace, Qt::SkipEmptyParts);
	if(parts.size() != ViewBoxFieldCount)
	{
		return std::nullopt;
	}
	const std::optional<double> w = parseFiniteDouble(parts.at(ViewBoxWidthIndex));
	const std::optional<double> h = parseFiniteDouble(parts.at(ViewBoxHeightIndex));
	if(!w.has_value() || !h.has_value() || *w <= 0.0 || *h <= 0.0)
	{
		return std::nullopt;
	}
	return QSizeF((*w / MathJaxUnitsPerEm) * fontSizePx, (*h / MathJaxUnitsPerEm) * fontSizePx);
}

void padViewBoxAroundMathAxis(QList<SvgAttr>& attrs)
{
	const std::optional<QString> viewBox = findAttr(attrs, u"viewBox"_s);
	if(!viewBox.has_value())
	{
		return;
	}
	static const QRegularExpression reWhitespace(u"\\s+"_s);
	const QStringList parts = viewBox->trimmed().split(reWhitespace, Qt::SkipEmptyParts);
	if(parts.size() != ViewBoxFieldCount)
	{
		return;
	}
	const std::optional<double> minX = parseFiniteDouble(parts.at(ViewBoxMinXIndex));
	const std::optional<double> minY = parseFiniteDouble(parts.at(ViewBoxMinYIndex));
	const std::optional<double> width = parseFiniteDouble(parts.at(ViewBoxWidthIndex));
	const std::optional<double> height = parseFiniteDouble(parts.at(ViewBoxHeightIndex));
	if(!minX.has_value() || !minY.has_value() || !width.has_value() || !height.has_value()
	   || *width <= 0.0 || *height <= 0.0)
	{
		return;
	}
	const double topExtent = std::max(0.0, MathJaxAxisY - *minY);
	const double bottomExtent = std::max(0.0, (*minY + *height) - MathJaxAxisY);
	const double halfH = std::max(topExtent, bottomExtent);
	if(halfH <= 0.0)
	{
		return;
	}
	const double newMinY = MathJaxAxisY - halfH;
	const double newHeight = 2.0 * halfH;
	setAttr(attrs, u"viewBox"_s,
	        u"%1 %2 %3 %4"_s.arg(
	            QString::number(*minX, 'g', SvgNumberPrecision),
	            QString::number(newMinY, 'g', SvgNumberPrecision),
	            QString::number(*width, 'g', SvgNumberPrecision),
	            QString::number(newHeight, 'g', SvgNumberPrecision)));
}

std::optional<double> parseSvgLengthPx(const QString& raw, double fontSizePx)
{
	QString trimmed = raw.trimmed();
	if(trimmed.endsWith(u"ex"_s, Qt::CaseInsensitive))
	{
		trimmed.chop(2);
		const std::optional<double> val = parseFiniteDouble(trimmed);
		return val.has_value() ? std::optional<double>(*val * MathJaxExPerEm * fontSizePx) : std::nullopt;
	}
	if(trimmed.endsWith(u"em"_s, Qt::CaseInsensitive))
	{
		trimmed.chop(2);
		const std::optional<double> val = parseFiniteDouble(trimmed);
		return val.has_value() ? std::optional<double>(*val * fontSizePx) : std::nullopt;
	}
	if(trimmed.endsWith(u"px"_s, Qt::CaseInsensitive))
	{
		trimmed.chop(2);
		return parseFiniteDouble(trimmed);
	}
	return parseFiniteDouble(trimmed);
}

QSizeF computeLogicalSize(const QList<SvgAttr>& attrs, double fontSizePx)
{
	if(const std::optional<QString> viewBox = findAttr(attrs, u"viewBox"_s))
	{
		if(const std::optional<QSizeF> vbSize = parseViewBoxLogicalSize(*viewBox, fontSizePx))
		{
			return *vbSize;
		}
	}
	const std::optional<QString> widthAttr = findAttr(attrs, u"width"_s);
	const std::optional<QString> heightAttr = findAttr(attrs, u"height"_s);
	if(widthAttr.has_value() && heightAttr.has_value())
	{
		const std::optional<double> w = parseSvgLengthPx(*widthAttr, fontSizePx);
		const std::optional<double> h = parseSvgLengthPx(*heightAttr, fontSizePx);
		if(w.has_value() && h.has_value() && *w > 0.0 && *h > 0.0)
		{
			return QSizeF(*w, *h);
		}
	}
	return {};
}

QString formatPx(double value)
{
	return QString::number(value, 'g', SvgNumberPrecision) + u"px"_s;
}

QString resolveCurrentColorInTags(const QString& svg, const QString& fgColorHex)
{
	static const QRegularExpression reTag(u"<[^>]+>"_s);
	static const QRegularExpression reCurrentColor(u"\\bcurrentColor\\b"_s, QRegularExpression::CaseInsensitiveOption);
	const QString escapedColor = escapeXmlAttr(fgColorHex);
	return replaceWith(svg, reTag, [&escapedColor](const QRegularExpressionMatch& match) {
		QString tag = match.captured(0);
		tag.replace(reCurrentColor, escapedColor);
		return tag;
	});
}

QSizeF resolveSvgLogicalSize(const QSvgRenderer& renderer, const QSizeF& logicalSize)
{
	QSizeF baseSize = logicalSize;
	if(!baseSize.isValid() || baseSize.isEmpty())
	{
		baseSize = QSizeF(renderer.defaultSize());
	}
	if(!baseSize.isValid() || baseSize.isEmpty())
	{
		baseSize = renderer.viewBoxF().size();
	}
	if(!baseSize.isValid() || baseSize.isEmpty())
	{
		return {};
	}
	return baseSize;
}

void initializeEngine(EngineState& state)
{
	state.initialized = true;
	QFile bundleFile(BundleResourcePath);
	if(!bundleFile.open(QIODevice::ReadOnly))
	{
		state.initError = u"Failed to open embedded MathJax bundle"_s;
		return;
	}
	const QString bundleCode = QString::fromUtf8(bundleFile.readAll());

	state.engine = std::make_unique<QJSEngine>();
	const QString polyfill = uR"JS(
if (typeof globalThis === 'undefined') { var globalThis = this; }
if (!String.prototype.replaceAll) {
	String.prototype.replaceAll = function(search, replacement) {
		if (search instanceof RegExp) {
			if (!search.global) { throw new TypeError('String.prototype.replaceAll called with a non-global RegExp'); }
			return this.replace(search, replacement);
		}
		var escaped = String(search).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
		return this.replace(new RegExp(escaped, 'g'), replacement);
	};
}
if (!String.prototype.matchAll) {
	String.prototype.matchAll = function(rx) {
		var flags = rx instanceof RegExp ? rx.flags : 'g';
		if (flags.indexOf('g') === -1) { throw new TypeError('String.prototype.matchAll called with a non-global RegExp'); }
		var clone = new RegExp(rx instanceof RegExp ? rx.source : String(rx), flags);
		var str = String(this);
		var matches = [];
		var m;
		while ((m = clone.exec(str)) !== null) {
			matches.push(m);
			if (m[0].length === 0) { clone.lastIndex++; }
		}
		return matches;
	};
}
if (!String.prototype.trimStart) {
	String.prototype.trimStart = String.prototype.trimLeft || function() { return this.replace(/^\s+/, ''); };
}
if (!String.prototype.trimEnd) {
	String.prototype.trimEnd = String.prototype.trimRight || function() { return this.replace(/\s+$/, ''); };
}
if (!String.prototype.padStart) {
	String.prototype.padStart = function(len, pad) {
		var s = String(this);
		var p = pad === undefined ? ' ' : String(pad);
		if (s.length >= len || p.length === 0) { return s; }
		var need = len - s.length;
		var prefix = '';
		while (prefix.length < need) { prefix += p; }
		return prefix.slice(0, need) + s;
	};
}
if (!String.prototype.padEnd) {
	String.prototype.padEnd = function(len, pad) {
		var s = String(this);
		var p = pad === undefined ? ' ' : String(pad);
		if (s.length >= len || p.length === 0) { return s; }
		var need = len - s.length;
		var suffix = '';
		while (suffix.length < need) { suffix += p; }
		return s + suffix.slice(0, need);
	};
}
if (!Object.entries) {
	Object.entries = function(obj) {
		var keys = Object.keys(obj);
		var out = new Array(keys.length);
		for (var i = 0; i < keys.length; ++i) { out[i] = [keys[i], obj[keys[i]]]; }
		return out;
	};
}
if (!Object.values) {
	Object.values = function(obj) {
		var keys = Object.keys(obj);
		var out = new Array(keys.length);
		for (var i = 0; i < keys.length; ++i) { out[i] = obj[keys[i]]; }
		return out;
	};
}
if (!Array.prototype.flat) {
	Array.prototype.flat = function(depth) {
		var d = depth === undefined ? 1 : Number(depth);
		var out = [];
		(function flatten(arr, cur) {
			for (var i = 0; i < arr.length; ++i) {
				if (i in arr) {
					if (cur > 0 && Array.isArray(arr[i])) { flatten(arr[i], cur - 1); }
					else { out.push(arr[i]); }
				}
			}
		})(this, d);
		return out;
	};
}
if (!Array.prototype.flatMap) {
	Array.prototype.flatMap = function(fn, thisArg) {
		return this.map(fn, thisArg).flat(1);
	};
}
)JS"_s;

	const QJSValue polyRes = state.engine->evaluate(polyfill, u"math-polyfill.js"_s);
	if(polyRes.isError())
	{
		state.initError = u"%1 (line %2)"_s.arg(polyRes.toString(), polyRes.property(u"lineNumber"_s).toString());
		return;
	}

	const QJSValue evalRes = state.engine->evaluate(bundleCode, u"mathjax-svg.global.js"_s);
	if(evalRes.isError())
	{
		state.initError = u"%1 (line %2)"_s.arg(evalRes.toString(), evalRes.property(u"lineNumber"_s).toString());
		return;
	}

	const QJSValue refMathObj = state.engine->globalObject().property(u"RefMath"_s);
	state.renderFn = refMathObj.property(u"renderSvg"_s);
	if(!state.renderFn.isCallable())
	{
		state.initError = u"Embedded MathJax bundle did not expose RefMath.renderSvg"_s;
	}
}

MathRenderResult executeRender(EngineState& state, const QString& tex, const QString& fgColorHex, qreal fontSizePx, bool display)
{
	if(tex.trimmed().isEmpty())
	{
		return {false, {}, {}, u"Empty formula"_s};
	}
	if(!state.initError.isEmpty() || !state.renderFn.isCallable())
	{
		const QString err = state.initError.isEmpty() ? u"Math renderer is not initialized"_s : state.initError;
		return {false, {}, {}, err};
	}

	const QJSValue rendered = state.renderFn.call({QJSValue(tex), QJSValue(display)});
	if(rendered.isError())
	{
		const QJSValue messageProp = rendered.property(u"message"_s);
		const QString messageText = messageProp.isString() && !messageProp.toString().isEmpty()
			? messageProp.toString()
			: rendered.toString();
		return {false, {}, {}, messageText.isEmpty() ? u"Failed to render formula"_s : messageText};
	}

	if(!rendered.property(u"ok"_s).toBool())
	{
		const QString err = rendered.property(u"error"_s).toString().trimmed();
		return {false, {}, {}, err.isEmpty() ? u"Failed to render formula"_s : err};
	}

	const QString rawSvg = rendered.property(u"svg"_s).toString();
	if(rawSvg.isEmpty())
	{
		return {false, {}, {}, u"MathJax renderer returned empty SVG"_s};
	}

	QSizeF logicalSize;
	QByteArray processed = postProcessMathSvg(rawSvg, fgColorHex, fontSizePx, &logicalSize, !display);
	return {true, std::move(processed), logicalSize, {}};
}

} // namespace

QByteArray postProcessMathSvg(const QString& rawSvg, const QString& fgColorHex, qreal fontSizePx, QSizeF* logicalSizeOut, bool centerMathAxis)
{
	static const QRegularExpression reSvgOpen(u"<svg\\b([^>]*?)(\\s*/?)>"_s);
	static const QRegularExpression reVerticalAlign(
		u"(?:^|;)\\s*vertical-align\\s*:[^;]*"_s,
		QRegularExpression::CaseInsensitiveOption);

	const QString effectiveFg = fgColorHex.trimmed().isEmpty() ? DefaultFgColor : fgColorHex.trimmed();
	const double effectiveFontSize = std::clamp(
		(std::isfinite(fontSizePx) && fontSizePx > 0.0) ? static_cast<double>(fontSizePx) : DefaultFontSizePx,
		MinFontSizePx,
		MaxFontSizePx);

	const QRegularExpressionMatch svgMatch = reSvgOpen.match(rawSvg);
	if(!svgMatch.hasMatch())
	{
		if(logicalSizeOut != nullptr)
		{
			*logicalSizeOut = {};
		}
		return resolveCurrentColorInTags(rawSvg, effectiveFg).toUtf8();
	}

	QList<SvgAttr> attrs = parseSvgAttributes(svgMatch.captured(1));
	if(centerMathAxis)
	{
		padViewBoxAroundMathAxis(attrs);
	}
	const QSizeF logicalSize = computeLogicalSize(attrs, effectiveFontSize);
	if(logicalSizeOut != nullptr)
	{
		*logicalSizeOut = logicalSize;
	}

	removeAttr(attrs, u"role"_s);
	removeAttr(attrs, u"focusable"_s);
	removeAttr(attrs, u"width"_s);
	removeAttr(attrs, u"height"_s);

	if(const std::optional<QString> style = findAttr(attrs, u"style"_s))
	{
		QString nextStyle = *style;
		nextStyle.replace(reVerticalAlign, QString{});
		nextStyle = cleanCssDeclarations(nextStyle);
		if(nextStyle.isEmpty())
		{
			removeAttr(attrs, u"style"_s);
		}
		else
		{
			setAttr(attrs, u"style"_s, nextStyle);
		}
	}

	if(!findAttr(attrs, u"xmlns"_s).has_value())
	{
		setAttr(attrs, u"xmlns"_s, SvgNamespace);
	}
	if(!findAttr(attrs, u"xmlns:xlink"_s).has_value())
	{
		setAttr(attrs, u"xmlns:xlink"_s, XlinkNamespace);
	}
	if(logicalSize.isValid() && !logicalSize.isEmpty())
	{
		setAttr(attrs, u"width"_s, formatPx(logicalSize.width()));
		setAttr(attrs, u"height"_s, formatPx(logicalSize.height()));
	}

	const QString closing = svgMatch.captured(2).contains(u'/') ? u" /"_s : QString{};
	const QString rebuiltOpen = u"<svg%1%2>"_s.arg(serializeAttrs(attrs), closing);

	QString out;
	out.reserve(rawSvg.size() + rebuiltOpen.size());
	out.append(QStringView(rawSvg).sliced(0, svgMatch.capturedStart()));
	out.append(rebuiltOpen);
	out.append(QStringView(rawSvg).sliced(svgMatch.capturedEnd()));
	return resolveCurrentColorInTags(out, effectiveFg).toUtf8();
}

QImage rasterizeMathSvg(const QByteArray& svg, const QSizeF& logicalSize, qreal dpr, const QSize& requestedSize, QString* errorOut)
{
	auto setError = [errorOut](const QString& message) {
		if(errorOut != nullptr)
		{
			*errorOut = message;
		}
	};
	if(errorOut != nullptr)
	{
		errorOut->clear();
	}
	if(svg.isEmpty())
	{
		setError(u"Empty math SVG"_s);
		return {};
	}
	QSvgRenderer renderer(svg);
	if(!renderer.isValid())
	{
		QXmlStreamReader xml(svg);
		while(!xml.atEnd())
		{
			xml.readNext();
		}
		if(xml.hasError())
		{
			setError(u"Invalid math SVG XML at line %1, column %2: %3"_s
				.arg(xml.lineNumber())
				.arg(xml.columnNumber())
				.arg(xml.errorString()));
		}
		else
		{
			setError(u"QSvgRenderer rejected math SVG"_s);
		}
		return {};
	}

	const QSizeF baseSize = resolveSvgLogicalSize(renderer, logicalSize);
	if(!baseSize.isValid() || baseSize.isEmpty())
	{
		setError(u"Math SVG has empty logical size"_s);
		return {};
	}
	const qreal safeDpr = (std::isfinite(dpr) && dpr > 0.0) ? dpr : 1.0;
	QSizeF targetPx;
	if(requestedSize.isValid() && !requestedSize.isEmpty())
	{
		targetPx = baseSize.scaled(QSizeF(requestedSize), Qt::KeepAspectRatio);
	}
	else
	{
		targetPx = QSizeF(baseSize.width() * safeDpr, baseSize.height() * safeDpr);
	}
	if(targetPx.width() > MaxRasterDim || targetPx.height() > MaxRasterDim)
	{
		targetPx.scale(QSizeF(MaxRasterDim, MaxRasterDim), Qt::KeepAspectRatio);
	}

	const QSize pixelSize(
		std::max(1, static_cast<int>(std::lround(targetPx.width()))),
		std::max(1, static_cast<int>(std::lround(targetPx.height()))));

	QImage image(pixelSize, QImage::Format_ARGB32_Premultiplied);
	if(image.isNull())
	{
		setError(u"Failed to allocate math raster image"_s);
		return {};
	}
	image.fill(Qt::transparent);
	QPainter painter(&image);
	painter.setRenderHint(QPainter::Antialiasing, true);
	painter.setRenderHint(QPainter::TextAntialiasing, true);
	renderer.render(&painter);
	painter.end();
	image.setDevicePixelRatio(safeDpr);
	return image;
}

MathRenderer::MathRenderer() = default;

MathRenderer::~MathRenderer()
{
	shutdown();
}

bool MathRenderer::isAvailable() const
{
#ifdef REF_GUI_HAS_MATH_BUNDLE
	return QFile::exists(BundleResourcePath);
#else
	return false;
#endif
}

bool MathRenderer::isEngineActive() const
{
	std::lock_guard lock(m_mutex);
	return m_engineActive;
}

void MathRenderer::setIdleTimeoutMs(int ms)
{
	std::lock_guard lock(m_mutex);
	m_idleTimeoutMs = std::max(MinIdleTimeoutMs, ms);
	m_cv.notify_all();
}

int MathRenderer::idleTimeoutMs() const
{
	std::lock_guard lock(m_mutex);
	return m_idleTimeoutMs;
}

void MathRenderer::shutdown()
{
	std::unique_ptr<QThread> workerToJoin;
	std::deque<Task> cancelled;
	{
		std::lock_guard lock(m_mutex);
		m_stopping = true;
		if(m_activeEngine != nullptr)
		{
			m_activeEngine->setInterrupted(true);
		}
		cancelled.swap(m_queue);
		m_cv.notify_all();
		workerToJoin = std::move(m_worker);
	}
	if(workerToJoin)
	{
		workerToJoin->wait();
	}
	for(Task& task : cancelled)
	{
		if(task.onDone)
		{
			task.onDone({false, {}, {}, u"Math renderer shut down"_s});
		}
	}
}

MathRenderResult MathRenderer::renderSync(const QString& tex, const QString& fgColorHex, qreal fontSizePx, bool display)
{
	if(!isAvailable())
	{
		return {false, {}, {}, u"Math renderer is not available"_s};
	}
	if(tex.trimmed().isEmpty())
	{
		return {false, {}, {}, u"Empty formula"_s};
	}
	auto promise = std::make_shared<std::promise<MathRenderResult>>();
	std::future<MathRenderResult> future = promise->get_future();
	renderAsync(tex, fgColorHex, fontSizePx, display, [promise](MathRenderResult result) {
		promise->set_value(std::move(result));
	});
	return future.get();
}

void MathRenderer::renderAsync(const QString& tex, const QString& fgColorHex, qreal fontSizePx, bool display, std::function<void(MathRenderResult)> onDone)
{
	if(!isAvailable())
	{
		if(onDone)
		{
			onDone({false, {}, {}, u"Math renderer is not available"_s});
		}
		return;
	}
	if(tex.trimmed().isEmpty())
	{
		if(onDone)
		{
			onDone({false, {}, {}, u"Empty formula"_s});
		}
		return;
	}

	bool shutDown = false;
	{
		std::lock_guard lock(m_mutex);
		if(m_stopping)
		{
			shutDown = true;
		}
		else
		{
			m_queue.push_back(Task{tex, fgColorHex, fontSizePx, display, std::move(onDone)});
			if(!m_workerRunning)
			{
				if(m_worker)
				{
					m_worker->wait();
					m_worker.reset();
				}
				m_workerRunning = true;
				std::unique_ptr<QThread> worker(QThread::create([this] { workerLoop(); }));
				worker->setStackSize(WorkerStackSizeBytes);
				worker->start();
				m_worker = std::move(worker);
			}
			m_cv.notify_one();
		}
	}

	if(shutDown && onDone)
	{
		onDone({false, {}, {}, u"Math renderer shut down"_s});
	}
}

void MathRenderer::workerLoop()
{
	EngineState state;
	auto lastActivity = std::chrono::steady_clock::now();

	for(;;)
	{
		Task task;
		{
			std::unique_lock lock(m_mutex);
			while(!m_stopping && m_queue.empty())
			{
				const auto deadline = lastActivity + std::chrono::milliseconds(m_idleTimeoutMs);
				if(std::chrono::steady_clock::now() >= deadline)
				{
					break;
				}
				m_cv.wait_until(lock, deadline);
			}

			if(m_stopping)
			{
				break;
			}

			if(m_queue.empty())
			{
				// Idle timeout expired: tear down QJSEngine outside the lock, then re-check queue.
				m_activeEngine = nullptr;
				m_engineActive = false;
				lock.unlock();
				state.clear();
				lock.lock();
				if(!m_stopping && !m_queue.empty())
				{
					lastActivity = std::chrono::steady_clock::now();
					continue;
				}
				m_workerRunning = false;
				return;
			}

			task = std::move(m_queue.front());
			m_queue.pop_front();
		}

		bool stopping = false;
		if(!state.initialized)
		{
			initializeEngine(state);
			std::lock_guard lock(m_mutex);
			stopping = m_stopping;
			if(!stopping)
			{
				m_activeEngine = state.engine.get();
				m_engineActive = state.engine != nullptr;
			}
		}
		if(stopping)
		{
			if(task.onDone)
			{
				task.onDone({false, {}, {}, u"Math renderer shut down"_s});
			}
			break;
		}

		MathRenderResult result = executeRender(state, task.tex, task.fgColorHex, task.fontSizePx, task.display);
		lastActivity = std::chrono::steady_clock::now();
		if(task.onDone)
		{
			task.onDone(std::move(result));
		}
	}

	{
		std::lock_guard lock(m_mutex);
		m_activeEngine = nullptr;
		m_engineActive = false;
	}
	state.clear();
	std::lock_guard lock(m_mutex);
	m_workerRunning = false;
}

} // namespace refgui::math
