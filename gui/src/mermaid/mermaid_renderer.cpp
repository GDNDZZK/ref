#include "mermaid/mermaid_renderer.h"

#include <QFile>
#include <QHash>
#include <QJSEngine>
#include <QJSValue>
#include <QPainter>
#include <QRectF>
#include <QRegularExpression>
#include <QSvgRenderer>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <future>
#include <memory>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::mermaid
{

namespace
{

constexpr int DefaultFontSize = 16;
constexpr int ShortHexLength = 3;
constexpr int FullHexLength = 6;
constexpr int ShortHexScale = 17;
constexpr int HexBase = 16;
constexpr int ByteMax = 255;
constexpr int HexByteWidth = 2;
constexpr double PercentScale = 100.0;
constexpr int MaxRasterDim = 4096;
constexpr int MinIdleTimeoutMs = 1;
// macOS worker threads default to 512 KiB; QJSEngine/V4 needs a full desktop stack for deep layout recursion.
constexpr uint WorkerStackSizeBytes = 8u * 1024u * 1024u;

const QString DefaultFontFamily = u"sans-serif"_s;
const QString DefaultFontMono = u"monospace"_s;
const QString DefaultRadius = u"4px"_s;
const QString DefaultBoldWeight = u"bold"_s;
const QString BundleResourcePath = u":/mermaid/pele.global.js"_s;

struct RgbColor
{
	int r = 0;
	int g = 0;
	int b = 0;
};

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

QHash<QString, QString> buildVarTable(const MermaidTheme& theme)
{
	const QString fontFamily = theme.fontFamily.trimmed().isEmpty() ? DefaultFontFamily : theme.fontFamily.trimmed();
	const QString fontMono = theme.fontFamilyMono.trimmed().isEmpty() ? DefaultFontMono : theme.fontFamilyMono.trimmed();
	return {
		{u"--_bg"_s, theme.bg},
		{u"--_fg"_s, theme.fg},
		{u"--_l"_s, theme.line},
		{u"--_c"_s, theme.accent},
		{u"--_m"_s, theme.muted},
		{u"--_s"_s, theme.surface},
		{u"--_a"_s, theme.surfaceAlt},
		{u"--_b"_s, theme.border},
		{u"--_r"_s, DefaultRadius},
		{u"--_fm"_s, fontMono},
		{u"--_hw"_s, DefaultBoldWeight},
		{u"--_tw"_s, DefaultBoldWeight},
		{u"--_w"_s, DefaultBoldWeight},
		{u"--pele-bg"_s, theme.bg},
		{u"--pele-fg"_s, theme.fg},
		{u"--pele-line"_s, theme.line},
		{u"--pele-accent"_s, theme.accent},
		{u"--pele-muted"_s, theme.muted},
		{u"--pele-surface"_s, theme.surface},
		{u"--pele-surface-alt"_s, theme.surfaceAlt},
		{u"--pele-border"_s, theme.border},
		{u"--pele-critical"_s, theme.error},
		{u"--pele-radius"_s, DefaultRadius},
		{u"--pele-font"_s, fontFamily},
		{u"--pele-font-mono"_s, fontMono},
		{u"--pele-heading-weight"_s, DefaultBoldWeight},
		{u"--pele-title-weight"_s, DefaultBoldWeight},
		{u"--pele-bold-weight"_s, DefaultBoldWeight},
	};
}

std::optional<RgbColor> parseHexColor(const QString& input)
{
	static const QRegularExpression reHexDigits(u"^[0-9a-fA-F]+$"_s);
	const QString trimmed = input.trimmed();
	if(!trimmed.startsWith(u'#'))
	{
		return std::nullopt;
	}
	const QString hex = trimmed.sliced(1);
	if(!reHexDigits.match(hex).hasMatch())
	{
		return std::nullopt;
	}
	bool ok = false;
	if(hex.size() == ShortHexLength)
	{
		const int r = QStringView(hex).sliced(0, 1).toInt(&ok, HexBase) * ShortHexScale;
		const int g = QStringView(hex).sliced(1, 1).toInt(&ok, HexBase) * ShortHexScale;
		const int b = QStringView(hex).sliced(2, 1).toInt(&ok, HexBase) * ShortHexScale;
		return RgbColor{r, g, b};
	}
	if(hex.size() == FullHexLength)
	{
		const int r = QStringView(hex).sliced(0, HexByteWidth).toInt(&ok, HexBase);
		const int g = QStringView(hex).sliced(2, HexByteWidth).toInt(&ok, HexBase);
		const int b = QStringView(hex).sliced(4, HexByteWidth).toInt(&ok, HexBase);
		return RgbColor{r, g, b};
	}
	return std::nullopt;
}

int clampByte(double value)
{
	const int rounded = static_cast<int>(std::lround(value));
	return std::clamp(rounded, 0, ByteMax);
}

QString mixSrgbHex(const RgbColor& a, const RgbColor& b, double weightA)
{
	const double weightB = 1.0 - weightA;
	const int r = clampByte(static_cast<double>(a.r) * weightA + static_cast<double>(b.r) * weightB);
	const int g = clampByte(static_cast<double>(a.g) * weightA + static_cast<double>(b.g) * weightB);
	const int bl = clampByte(static_cast<double>(a.b) * weightA + static_cast<double>(b.b) * weightB);
	return u"#%1%2%3"_s
		.arg(r, HexByteWidth, HexBase, u'0')
		.arg(g, HexByteWidth, HexBase, u'0')
		.arg(bl, HexByteWidth, HexBase, u'0');
}

QString resolveColorMix(const QString& svg, const QString& bgHex)
{
	static const QRegularExpression reColorMix(
		uR"(color-mix\(\s*in\s+srgb\s*,\s*([^,)]+?)\s+([+-]?\d+(?:\.\d+)?)%\s*,\s*([^)]+?)\s*\))"_s,
		QRegularExpression::CaseInsensitiveOption);

	return replaceWith(svg, reColorMix, [&bgHex](const QRegularExpressionMatch& match) {
		bool ok = false;
		const double pct = match.captured(2).toDouble(&ok);
		if(!ok || !std::isfinite(pct) || pct < 0.0 || pct > PercentScale)
		{
			return match.captured(0);
		}
		const std::optional<RgbColor> c1 = parseHexColor(match.captured(1));
		if(!c1.has_value())
		{
			return match.captured(0);
		}
		const QString c2Raw = match.captured(3);
		const QString c2Source = c2Raw.trimmed().compare(u"transparent"_s, Qt::CaseInsensitive) == 0 ? bgHex : c2Raw;
		const std::optional<RgbColor> c2 = parseHexColor(c2Source);
		if(!c2.has_value())
		{
			return match.captured(0);
		}
		return mixSrgbHex(*c1, *c2, pct / PercentScale);
	});
}

QString finalizeRootSvg(const QString& svg, const QString& fontFamily, const QString& bg)
{
	static const QRegularExpression reSvgOpen(u"<svg\\b([^>]*?)(\\s*/?)>"_s);
	static const QRegularExpression reHasFontFamily(u"\\sfont-family\\s*="_s, QRegularExpression::CaseInsensitiveOption);
	static const QRegularExpression reHasFontSize(u"\\sfont-size\\s*="_s, QRegularExpression::CaseInsensitiveOption);

	const QRegularExpressionMatch match = reSvgOpen.match(svg);
	if(!match.hasMatch())
	{
		return svg;
	}
	QString nextAttrs = match.captured(1);
	if(!reHasFontFamily.match(nextAttrs).hasMatch())
	{
		nextAttrs += u" font-family=\"%1\""_s.arg(escapeXmlAttr(fontFamily));
	}
	if(!reHasFontSize.match(nextAttrs).hasMatch())
	{
		nextAttrs += u" font-size=\"%1\""_s.arg(DefaultFontSize);
	}
	const QString closing = match.captured(2);
	QString replacement;
	if(closing.contains(u'/'))
	{
		replacement = u"<svg%1%2>"_s.arg(nextAttrs, closing);
	}
	else
	{
		replacement = u"<svg%1><rect width=\"100%\" height=\"100%\" fill=\"%2\" />"_s.arg(nextAttrs, escapeXmlAttr(bg));
	}
	QString out;
	out.reserve(svg.size() + replacement.size());
	out.append(QStringView(svg).sliced(0, match.capturedStart()));
	out.append(replacement);
	out.append(QStringView(svg).sliced(match.capturedEnd()));
	return out;
}

void initializeEngine(EngineState& state)
{
	state.initialized = true;
	QFile bundleFile(BundleResourcePath);
	if(!bundleFile.open(QIODevice::ReadOnly))
	{
		state.initError = u"Failed to open embedded Mermaid bundle"_s;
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

	const QJSValue polyRes = state.engine->evaluate(polyfill, u"mermaid-polyfill.js"_s);
	if(polyRes.isError())
	{
		state.initError = polyRes.toString();
		return;
	}

	const QJSValue evalRes = state.engine->evaluate(bundleCode, u"pele.global.js"_s);
	if(evalRes.isError())
	{
		state.initError = evalRes.toString();
		return;
	}

	const QJSValue peleObj = state.engine->globalObject().property(u"pele"_s);
	state.renderFn = peleObj.property(u"render"_s);
	if(!state.renderFn.isCallable())
	{
		state.initError = u"Embedded Mermaid bundle did not expose pele.render"_s;
	}
}

MermaidRenderResult executeRender(EngineState& state, const QString& source, const MermaidTheme& theme)
{
	if(source.trimmed().isEmpty())
	{
		return {false, {}, {}, u"Empty diagram"_s};
	}
	if(!state.initError.isEmpty() || !state.renderFn.isCallable())
	{
		const QString err = state.initError.isEmpty() ? u"Mermaid renderer is not initialized"_s : state.initError;
		return {false, {}, {}, err};
	}

	QJSValue options = state.engine->newObject();
	if(!theme.fontFamily.trimmed().isEmpty())
	{
		options.setProperty(u"fontFamily"_s, theme.fontFamily.trimmed());
	}
	if(!theme.fontFamilyMono.trimmed().isEmpty())
	{
		options.setProperty(u"fontFamilyMono"_s, theme.fontFamilyMono.trimmed());
	}

	const QJSValue rendered = state.renderFn.call({QJSValue(source), options});
	if(rendered.isError())
	{
		const QJSValue messageProp = rendered.property(u"message"_s);
		const QString messageText = messageProp.isString() && !messageProp.toString().isEmpty()
			? messageProp.toString()
			: rendered.toString();
		return {false, {}, {}, messageText.isEmpty() ? u"Failed to render diagram"_s : messageText};
	}

	const QString rawSvg = rendered.property(u"svg"_s).toString();
	if(rawSvg.isEmpty())
	{
		return {false, {}, {}, u"Mermaid renderer returned empty SVG"_s};
	}

	const double width = rendered.property(u"width"_s).toNumber();
	const double height = rendered.property(u"height"_s).toNumber();
	const QSizeF logicalSize(
		std::isfinite(width) && width > 0.0 ? width : 0.0,
		std::isfinite(height) && height > 0.0 ? height : 0.0);

	return {true, postProcessSvg(rawSvg, theme), logicalSize, {}};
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

} // namespace

QString MermaidTheme::cacheKey() const
{
	const QStringList parts = {
		bg,
		fg,
		line,
		accent,
		muted,
		surface,
		surfaceAlt,
		border,
		error,
		fontFamily,
		fontFamilyMono,
	};
	return parts.join(u'\0');
}

QByteArray postProcessSvg(const QString& rawSvg, const MermaidTheme& theme)
{
	static const QRegularExpression reStyleAttr(u"(\\s)style=\"([^\"]*)\""_s);
	static const QRegularExpression rePrivateVarDecl(u"(?:^|;)\\s*--_[a-zA-Z0-9-]+\\s*:[^;]*"_s);
	static const QRegularExpression reCssVar(uR"(var\(\s*(--(?:_[a-zA-Z0-9-]+|pele-[a-zA-Z0-9-]+))\s*(?:,\s*([^)]*))?\))"_s);
	static const QRegularExpression reStyleRx(
		u"(?:^|;)\\s*rx\\s*:\\s*(\\d+(?:\\.\\d+)?)(?:px)?\\s*(?=;|$)"_s,
		QRegularExpression::CaseInsensitiveOption);

	const QString fontFamily = theme.fontFamily.trimmed().isEmpty() ? DefaultFontFamily : theme.fontFamily.trimmed();
	const QHash<QString, QString> vars = buildVarTable(theme);

	// 1. Drop --_* custom property definitions on inline style attributes.
	const QString withoutPrivateVars = replaceWith(rawSvg, reStyleAttr, [](const QRegularExpressionMatch& match) {
		QString rawStyle = match.captured(2);
		rawStyle.replace(rePrivateVarDecl, QString{});
		const QString cleaned = cleanCssDeclarations(rawStyle);
		return cleaned.isEmpty() ? QString{} : u"%1style=\"%2\""_s.arg(match.captured(1), cleaned);
	});

	// 2. Resolve var(--_*) and var(--pele-*, fallback) tokens.
	const QString withResolvedVars = replaceWith(withoutPrivateVars, reCssVar, [&vars](const QRegularExpressionMatch& match) {
		const QString name = match.captured(1);
		const auto it = vars.constFind(name);
		if(it != vars.constEnd())
		{
			return escapeXmlAttr(*it);
		}
		const QString fallback = match.captured(2).trimmed();
		if(!fallback.isEmpty())
		{
			return escapeXmlAttr(fallback);
		}
		return match.captured(0);
	});

	// 3. Evaluate color-mix(in srgb, #hex1 P%, #hex2 | transparent) into #rrggbb.
	const QString withResolvedMix = resolveColorMix(withResolvedVars, theme.bg);

	// 4. Convert style="rx:<N>px" into standalone SVG rx/ry attributes.
	const QString withRxAttrs = replaceWith(withResolvedMix, reStyleAttr, [](const QRegularExpressionMatch& match) {
		const QString ws = match.captured(1);
		const QString rawStyle = match.captured(2);
		QString rxValue;
		const QString withoutRx = replaceWith(rawStyle, reStyleRx, [&rxValue](const QRegularExpressionMatch& rxMatch) {
			rxValue = rxMatch.captured(1);
			return QString{};
		});
		const QString cleaned = cleanCssDeclarations(withoutRx);
		if(rxValue.isEmpty())
		{
			return cleaned.isEmpty() ? QString{} : u"%1style=\"%2\""_s.arg(ws, cleaned);
		}
		const QString rxAttrs = u"rx=\"%1\" ry=\"%1\""_s.arg(rxValue);
		return cleaned.isEmpty() ? u"%1%2"_s.arg(ws, rxAttrs) : u"%1style=\"%2\" %3"_s.arg(ws, cleaned, rxAttrs);
	});

	// 5. Ensure root <svg> carries explicit font attributes and a solid theme backdrop.
	return finalizeRootSvg(withRxAttrs, fontFamily, theme.bg).toUtf8();
}

QImage rasterizeMermaidSvg(const QByteArray& svg, const QSizeF& logicalSize, qreal dpr, const QSize& requestedSize)
{
	if(svg.isEmpty())
	{
		return {};
	}
	QSvgRenderer renderer(svg);
	if(!renderer.isValid())
	{
		return {};
	}

	const QSizeF baseSize = resolveSvgLogicalSize(renderer, logicalSize);
	if(!baseSize.isValid() || baseSize.isEmpty())
	{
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

MermaidSvgDocument::MermaidSvgDocument() = default;

MermaidSvgDocument::~MermaidSvgDocument() = default;

MermaidSvgDocument::MermaidSvgDocument(MermaidSvgDocument&&) noexcept = default;

MermaidSvgDocument& MermaidSvgDocument::operator=(MermaidSvgDocument&&) noexcept = default;

bool MermaidSvgDocument::load(const QByteArray& svg, const QSizeF& logicalSize)
{
	if(svg.isEmpty())
	{
		clear();
		return false;
	}
	auto renderer = std::make_unique<QSvgRenderer>(svg);
	if(!renderer->isValid())
	{
		clear();
		return false;
	}
	const QSizeF resolvedSize = resolveSvgLogicalSize(*renderer, logicalSize);
	if(!resolvedSize.isValid() || resolvedSize.isEmpty())
	{
		clear();
		return false;
	}
	m_renderer = std::move(renderer);
	m_logicalSize = resolvedSize;
	return true;
}

void MermaidSvgDocument::clear()
{
	m_renderer.reset();
	m_logicalSize = {};
}

bool MermaidSvgDocument::isValid() const
{
	return m_renderer != nullptr && m_renderer->isValid() && m_logicalSize.isValid() && !m_logicalSize.isEmpty();
}

QSizeF MermaidSvgDocument::logicalSize() const
{
	return m_logicalSize;
}

void MermaidSvgDocument::render(QPainter* painter, const QRectF& targetRect) const
{
	if(painter == nullptr || !isValid() || targetRect.isEmpty())
	{
		return;
	}
	painter->save();
	painter->setRenderHint(QPainter::Antialiasing, true);
	painter->setRenderHint(QPainter::TextAntialiasing, true);
	m_renderer->render(painter, targetRect);
	painter->restore();
}

MermaidRenderer::MermaidRenderer() = default;

MermaidRenderer::~MermaidRenderer()
{
	shutdown();
}

bool MermaidRenderer::isAvailable() const
{
#ifdef REF_GUI_HAS_MERMAID_BUNDLE
	return QFile::exists(BundleResourcePath);
#else
	return false;
#endif
}

bool MermaidRenderer::isEngineActive() const
{
	std::lock_guard lock(m_mutex);
	return m_engineActive;
}

void MermaidRenderer::setIdleTimeoutMs(int ms)
{
	std::lock_guard lock(m_mutex);
	m_idleTimeoutMs = std::max(MinIdleTimeoutMs, ms);
	m_cv.notify_all();
}

int MermaidRenderer::idleTimeoutMs() const
{
	std::lock_guard lock(m_mutex);
	return m_idleTimeoutMs;
}

void MermaidRenderer::shutdown()
{
	std::unique_ptr<QThread> workerToJoin;
	std::deque<Task> cancelled;
	{
		std::lock_guard lock(m_mutex);
		m_stopping = true;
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
			task.onDone({false, {}, {}, u"Mermaid renderer shut down"_s});
		}
	}
}

MermaidRenderResult MermaidRenderer::renderSync(const QString& source, const MermaidTheme& theme)
{
	if(!isAvailable())
	{
		return {false, {}, {}, u"Mermaid renderer is not available"_s};
	}
	if(source.trimmed().isEmpty())
	{
		return {false, {}, {}, u"Empty diagram"_s};
	}
	auto promise = std::make_shared<std::promise<MermaidRenderResult>>();
	std::future<MermaidRenderResult> future = promise->get_future();
	renderAsync(source, theme, [promise](MermaidRenderResult result) {
		promise->set_value(std::move(result));
	});
	return future.get();
}

void MermaidRenderer::renderAsync(const QString& source, const MermaidTheme& theme, std::function<void(MermaidRenderResult)> onDone)
{
	if(!isAvailable())
	{
		if(onDone)
		{
			onDone({false, {}, {}, u"Mermaid renderer is not available"_s});
		}
		return;
	}
	if(source.trimmed().isEmpty())
	{
		if(onDone)
		{
			onDone({false, {}, {}, u"Empty diagram"_s});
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
			m_queue.push_back(Task{source, theme, std::move(onDone)});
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
		onDone({false, {}, {}, u"Mermaid renderer shut down"_s});
	}
}

void MermaidRenderer::workerLoop()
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
				lock.unlock();
				state.clear();
				lock.lock();
				if(!m_stopping && !m_queue.empty())
				{
					m_engineActive = false;
					lastActivity = std::chrono::steady_clock::now();
					continue;
				}
				m_engineActive = false;
				m_workerRunning = false;
				return;
			}

			task = std::move(m_queue.front());
			m_queue.pop_front();
		}

		if(!state.initialized)
		{
			initializeEngine(state);
			std::lock_guard lock(m_mutex);
			m_engineActive = state.engine != nullptr;
		}

		MermaidRenderResult result = executeRender(state, task.source, task.theme);
		lastActivity = std::chrono::steady_clock::now();
		if(task.onDone)
		{
			task.onDone(std::move(result));
		}
	}

	state.clear();
	std::lock_guard lock(m_mutex);
	m_engineActive = false;
	m_workerRunning = false;
}

} // namespace refgui::mermaid
