#include "mermaid/mermaid_renderer.h"
#include "mermaid/svg_preview.h"
#include <QFile>
#include <QFont>
#include <QFontMetricsF>
#include <QGuiApplication>
#include <QHash>
#include <QJSEngine>
#include <QJSValue>
#include <QObject>
#include <QPainter>
#include <QRectF>
#include <QRegularExpression>
#include <QStringList>
#include <QStringView>
#include <QSvgRenderer>
#include <QXmlStreamReader>
#include <QSet>
#include <QStringDecoder>
#include <QXmlStreamWriter>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstddef>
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
constexpr int ViewBoxFieldCount = 4;
constexpr int ViewBoxXIndex = 0;
constexpr int ViewBoxYIndex = 1;
constexpr int ViewBoxWidthIndex = 2;
constexpr int ViewBoxHeightIndex = 3;
constexpr int SvgFormatPrecision = 10;
// macOS worker threads default to 512 KiB; QJSEngine/V4 needs a full desktop stack for deep layout recursion.
constexpr uint WorkerStackSizeBytes = 8u * 1024u * 1024u;
constexpr int StyleBold = 1;
constexpr int StyleItalic = 2;
constexpr int StyleMono = 4;
constexpr int StyleMask = StyleBold | StyleItalic | StyleMono;
constexpr qsizetype MaxMeasureCacheEntries = 4096;
constexpr double FractionalFontEpsilon = 1e-3;
constexpr double SizeCacheQuantScale = 1000.0;
constexpr double MaxQuantizedSizePx = 100000.0;
constexpr double SmallerFontScale = 0.8;
constexpr double SubBaselineShiftRatio = 0.25;
constexpr double SuperBaselineShiftRatio = 0.35;
constexpr int BoldWeightThreshold = 600;
constexpr double HalfDivisor = 2.0;
constexpr qsizetype MinQuotedLength = 2;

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

struct MeasureCacheKey
{
	int style = 0;
	qint64 quantizedSize = 0;
	QString text;

	bool operator==(const MeasureCacheKey& other) const = default;
};

size_t qHash(const MeasureCacheKey& key, size_t seed = 0) noexcept
{
	return qHashMulti(seed, key.style, key.quantizedSize, key.text);
}

QStringList parseFontFamilies(const QString& cssFontList)
{
	QStringList out;
	const QStringList parts = cssFontList.split(u',', Qt::SkipEmptyParts);
	for(const QString& part : parts)
	{
		QString trimmed = part.trimmed();
		if(trimmed.size() >= MinQuotedLength)
		{
			const QChar first = trimmed.front();
			const QChar last = trimmed.back();
			if((first == u'"' && last == u'"') || (first == u'\'' && last == u'\''))
			{
				trimmed = trimmed.sliced(1, trimmed.size() - MinQuotedLength).trimmed();
			}
		}
		if(!trimmed.isEmpty())
		{
			out.push_back(trimmed);
		}
	}
	return out;
}

QFont makeMermaidFont(const QStringList& families, double sizePx, bool bold, bool italic)
{
	const double effectivePx = std::clamp(
		(std::isfinite(sizePx) && sizePx > 0.0) ? sizePx : static_cast<double>(DefaultFontSize),
		1.0,
		MaxQuantizedSizePx);
	const int intPx = std::max(1, static_cast<int>(std::lround(effectivePx)));
	// QFont() inherits the application default font; in Qt 6, QFontMetricsF uses a per-thread
	// QFontCache (QThreadStorage), so font construction and measurement are thread-safe on the worker.
	QFont font;
	if(!families.isEmpty())
	{
		font.setFamilies(families);
	}
	font.setBold(bold);
	font.setItalic(italic);
	font.setPixelSize(intPx);
	return font;
}

double measureTextWidth(const QString& text, const QStringList& families, double sizePx, bool bold, bool italic)
{
	if(qGuiApp == nullptr || text.isEmpty())
	{
		return 0.0;
	}
	const double effectivePx = std::clamp(
		(std::isfinite(sizePx) && sizePx > 0.0) ? sizePx : static_cast<double>(DefaultFontSize),
		1.0,
		MaxQuantizedSizePx);
	const int intPx = std::max(1, static_cast<int>(std::lround(effectivePx)));
	const QFont font = makeMermaidFont(families, effectivePx, bold, italic);
	const double measured = std::max(0.0, QFontMetricsF(font).horizontalAdvance(text));
	if(std::abs(effectivePx - static_cast<double>(intPx)) > FractionalFontEpsilon)
	{
		return measured * (effectivePx / static_cast<double>(intPx));
	}
	return measured;
}

class QtTextMeasurer : public QObject
{
	Q_OBJECT

public:
	explicit QtTextMeasurer(QObject* parent = nullptr)
		: QObject(parent)
	{
	}

	void setFontFamilies(const QString& sans, const QString& mono)
	{
		QStringList nextSans = parseFontFamilies(sans);
		QStringList nextMono = parseFontFamilies(mono);
		if(nextSans == m_sansFamilies && nextMono == m_monoFamilies)
		{
			return;
		}
		m_sansFamilies = std::move(nextSans);
		m_monoFamilies = std::move(nextMono);
		m_cache.clear();
	}

	Q_INVOKABLE double width(const QString& text, double size, int style)
	{
		if(text.isEmpty())
		{
			return 0.0;
		}
		const double effectiveSize = (std::isfinite(size) && size > 0.0)
			? size
			: static_cast<double>(DefaultFontSize);
		const int maskedStyle = style & StyleMask;
		const double clampedForKey = std::clamp(effectiveSize, 0.0, MaxQuantizedSizePx);
		const qint64 quantizedSize = static_cast<qint64>(std::llround(clampedForKey * SizeCacheQuantScale));
		const MeasureCacheKey key{maskedStyle, quantizedSize, text};
		if(const auto it = m_cache.constFind(key); it != m_cache.constEnd())
		{
			return *it;
		}
		const bool bold = (maskedStyle & StyleBold) != 0;
		const bool italic = (maskedStyle & StyleItalic) != 0;
		const bool mono = (maskedStyle & StyleMono) != 0;
		const QStringList& families = mono ? m_monoFamilies : m_sansFamilies;
		const double measured = measureTextWidth(text, families, effectiveSize, bold, italic);
		if(m_cache.size() >= MaxMeasureCacheEntries)
		{
			m_cache.clear();
		}
		m_cache.insert(key, measured);
		return measured;
	}

private:
	QStringList m_sansFamilies;
	QStringList m_monoFamilies;
	QHash<MeasureCacheKey, double> m_cache;
};

struct EngineState
{
	std::unique_ptr<QJSEngine> engine;
	std::unique_ptr<QtTextMeasurer> measurer;
	QJSValue renderFn;
	QJSValue measurerJs;
	QString initError;
	bool initialized = false;

	void clear()
	{
		// QJSValue must be released before destroying the owning QJSEngine,
		// and QJSEngine must be destroyed before the exposed QObject measurer.
		renderFn = QJSValue();
		measurerJs = QJSValue();
		engine.reset();
		measurer.reset();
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

QString escapeXmlText(const QString& value)
{
	QString escaped = value;
	escaped.replace(u'&', u"&amp;"_s);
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

std::optional<double> parseFiniteDouble(const QString& raw)
{
	bool ok = false;
	const double val = raw.trimmed().toDouble(&ok);
	if(!ok || !std::isfinite(val))
	{
		return std::nullopt;
	}
	return val;
}

std::optional<double> parseSvgCoordPx(const QString& raw)
{
	QString trimmed = raw.trimmed();
	if(trimmed.endsWith(u"px"_s, Qt::CaseInsensitive))
	{
		trimmed.chop(u"px"_s.size());
		trimmed = trimmed.trimmed();
	}
	return parseFiniteDouble(trimmed);
}

std::optional<QString> findStyleProperty(const QString& style, QStringView propName)
{
	std::optional<QString> result;
	const QStringList decls = style.split(u';', Qt::SkipEmptyParts);
	for(const QString& decl : decls)
	{
		const qsizetype colon = decl.indexOf(u':');
		if(colon <= 0)
		{
			continue;
		}
		const QString key = decl.sliced(0, colon).trimmed();
		if(key.compare(propName, Qt::CaseInsensitive) == 0)
		{
			result = decl.sliced(colon + 1).trimmed();
		}
	}
	return result;
}

QString removeStyleProperty(const QString& style, QStringView propName)
{
	QStringList kept;
	const QStringList decls = style.split(u';', Qt::SkipEmptyParts);
	for(const QString& decl : decls)
	{
		const qsizetype colon = decl.indexOf(u':');
		if(colon <= 0)
		{
			const QString trimmed = decl.trimmed();
			if(!trimmed.isEmpty())
			{
				kept.push_back(trimmed);
			}
			continue;
		}
		const QString key = decl.sliced(0, colon).trimmed();
		if(key.compare(propName, Qt::CaseInsensitive) != 0)
		{
			kept.push_back(decl.trimmed());
		}
	}
	return kept.join(u';');
}

struct SvgAttr
{
	QString name;
	QString value;
};

std::optional<QString> findAttr(const QList<SvgAttr>& attrs, QStringView name)
{
	for(const SvgAttr& attr : attrs)
	{
		if(attr.name == name)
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
		if(attr.name == name)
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
		return attr.name == name;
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

std::optional<QString> resolveSpanStyleProp(const QList<SvgAttr>& attrs, QStringView propName)
{
	if(const std::optional<QString> style = findAttr(attrs, u"style"_s))
	{
		if(const std::optional<QString> fromStyle = findStyleProperty(*style, propName))
		{
			return fromStyle;
		}
	}
	return findAttr(attrs, propName);
}

void stripSpanStyleProp(QList<SvgAttr>& attrs, QStringView propName)
{
	const std::optional<QString> style = findAttr(attrs, u"style"_s);
	if(!style.has_value())
	{
		return;
	}
	const QString nextStyle = cleanCssDeclarations(removeStyleProperty(*style, propName));
	if(nextStyle.isEmpty())
	{
		removeAttr(attrs, u"style"_s);
	}
	else
	{
		setAttr(attrs, u"style"_s, nextStyle);
	}
}

QList<SvgAttr> mergeAttributes(const QList<SvgAttr>& parentAttrs, const QXmlStreamAttributes& childAttrs)
{
	QList<SvgAttr> merged = parentAttrs;
	QStringList childStyles;
	for(const QXmlStreamAttribute& childAttr : childAttrs)
	{
		const QString name = childAttr.qualifiedName().toString();
		const QString value = childAttr.value().toString();
		if(name == u"style"_s)
		{
			childStyles.push_back(value);
		}
		else
		{
			setAttr(merged, name, value);
			stripSpanStyleProp(merged, name);
		}
	}
	for(const QString& childStyle : childStyles)
	{
		const std::optional<QString> currentStyle = findAttr(merged, u"style"_s);
		const QString combined = currentStyle.has_value() ? (*currentStyle + u";"_s + childStyle) : childStyle;
		const QString cleaned = cleanCssDeclarations(combined);
		if(cleaned.isEmpty())
		{
			removeAttr(merged, u"style"_s);
		}
		else
		{
			setAttr(merged, u"style"_s, cleaned);
		}
	}
	return merged;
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

QString formatSvgNumber(double value)
{
	const double normalized = (value == 0.0) ? 0.0 : value;
	return QString::number(normalized, 'g', SvgFormatPrecision);
}

QString capturedAttrValue(const QRegularExpressionMatch& match)
{
	constexpr int DoubleQuoteGroup = 1;
	constexpr int SingleQuoteGroup = 2;
	return match.captured(DoubleQuoteGroup).isNull() ? match.captured(SingleQuoteGroup) : match.captured(DoubleQuoteGroup);
}

std::optional<double> parsePositiveSvgLength(const QString& raw)
{
	QString trimmed = raw.trimmed();
	if(trimmed.isEmpty() || trimmed.endsWith(u'%'))
	{
		return std::nullopt;
	}
	if(trimmed.endsWith(u"px"_s, Qt::CaseInsensitive))
	{
		trimmed.chop(u"px"_s.size());
		trimmed = trimmed.trimmed();
	}
	bool ok = false;
	const double value = trimmed.toDouble(&ok);
	if(!ok || !std::isfinite(value) || value <= 0.0)
	{
		return std::nullopt;
	}
	return value;
}

std::optional<QRectF> parseSvgBackdropRect(const QString& attrs)
{
	static const QRegularExpression reViewBox(
		uR"RE((?:^|\s)viewBox\s*=\s*(?:"([^"]*)"|'([^']*)'))RE"_s,
		QRegularExpression::CaseInsensitiveOption);
	static const QRegularExpression reWidth(
		uR"RE((?:^|\s)width\s*=\s*(?:"([^"]*)"|'([^']*)'))RE"_s,
		QRegularExpression::CaseInsensitiveOption);
	static const QRegularExpression reHeight(
		uR"RE((?:^|\s)height\s*=\s*(?:"([^"]*)"|'([^']*)'))RE"_s,
		QRegularExpression::CaseInsensitiveOption);
	static const QRegularExpression reViewBoxSep(u"[\\s,]+"_s);

	const QRegularExpressionMatch vbMatch = reViewBox.match(attrs);
	if(vbMatch.hasMatch())
	{
		const QStringList parts = capturedAttrValue(vbMatch).split(reViewBoxSep, Qt::SkipEmptyParts);
		if(parts.size() == ViewBoxFieldCount)
		{
			bool okX = false;
			bool okY = false;
			bool okW = false;
			bool okH = false;
			const double x = parts.at(ViewBoxXIndex).toDouble(&okX);
			const double y = parts.at(ViewBoxYIndex).toDouble(&okY);
			const double w = parts.at(ViewBoxWidthIndex).toDouble(&okW);
			const double h = parts.at(ViewBoxHeightIndex).toDouble(&okH);
			if(okX && okY && okW && okH
			   && std::isfinite(x) && std::isfinite(y) && std::isfinite(w) && std::isfinite(h)
			   && w > 0.0 && h > 0.0)
			{
				return QRectF(x, y, w, h);
			}
		}
	}

	const QRegularExpressionMatch wMatch = reWidth.match(attrs);
	const QRegularExpressionMatch hMatch = reHeight.match(attrs);
	if(wMatch.hasMatch() && hMatch.hasMatch())
	{
		const std::optional<double> w = parsePositiveSvgLength(capturedAttrValue(wMatch));
		const std::optional<double> h = parsePositiveSvgLength(capturedAttrValue(hMatch));
		if(w.has_value() && h.has_value())
		{
			return QRectF(0.0, 0.0, *w, *h);
		}
	}

	return std::nullopt;
}

bool isBoldFontWeight(const QString& raw)
{
	const QString trimmed = raw.trimmed();
	if(trimmed.compare(u"bold"_s, Qt::CaseInsensitive) == 0
	   || trimmed.compare(u"bolder"_s, Qt::CaseInsensitive) == 0)
	{
		return true;
	}
	bool ok = false;
	const int weight = trimmed.toInt(&ok);
	return ok && weight >= BoldWeightThreshold;
}

bool isItalicFontStyle(const QString& raw)
{
	const QString trimmed = raw.trimmed();
	return trimmed.compare(u"italic"_s, Qt::CaseInsensitive) == 0
		|| trimmed.compare(u"oblique"_s, Qt::CaseInsensitive) == 0;
}

struct TextSpan
{
	QString text;
	QList<SvgAttr> attrs;
	double fontSizePx = static_cast<double>(DefaultFontSize);
	bool bold = false;
	bool italic = false;
	double yOffset = 0.0;
};

struct VisualLine
{
	QString baseX;
	QString baseY;
	QList<SvgAttr> baseAttrs;
	QList<TextSpan> spans;
};

struct SpanStackFrame
{
	QList<SvgAttr> attrs;
	double fontSizePx = static_cast<double>(DefaultFontSize);
	double yOffset = 0.0;
};

std::optional<QString> findXmlAttr(const QXmlStreamAttributes& attrs, QStringView qualifiedName)
{
	for(const QXmlStreamAttribute& attr : attrs)
	{
		if(attr.qualifiedName() == qualifiedName)
		{
			return attr.value().toString();
		}
	}
	return std::nullopt;
}

std::optional<double> parseFontSizeValue(const QString& raw, double parentFontSize, bool* isSmaller = nullptr)
{
	QString fsToken = raw.trimmed();
	if(fsToken.compare(u"smaller"_s, Qt::CaseInsensitive) == 0)
	{
		if(isSmaller != nullptr)
		{
			*isSmaller = true;
		}
		return SmallerFontScale * parentFontSize;
	}
	if(isSmaller != nullptr)
	{
		*isSmaller = false;
	}
	if(fsToken.endsWith(u"px"_s, Qt::CaseInsensitive))
	{
		fsToken.chop(u"px"_s.size());
	}
	if(const std::optional<double> parsed = parseFiniteDouble(fsToken); parsed.has_value() && *parsed > 0.0)
	{
		return *parsed;
	}
	return std::nullopt;
}

void applySpanFontAndBaseline(SpanStackFrame& frame, const QXmlStreamAttributes& ownAttrs, double parentFontSize, double parentYOffset)
{
	const std::optional<QString> ownStyle = findXmlAttr(ownAttrs, u"style"_s);
	const std::optional<QString> styleFs = ownStyle.has_value() ? findStyleProperty(*ownStyle, u"font-size"_s) : std::nullopt;
	const std::optional<QString> attrFs = findXmlAttr(ownAttrs, u"font-size"_s);
	const std::optional<QString> ownFs = styleFs.has_value() ? styleFs : attrFs;
	frame.fontSizePx = parentFontSize;
	if(ownFs.has_value())
	{
		bool isSmaller = false;
		if(const std::optional<double> parsed = parseFontSizeValue(*ownFs, parentFontSize, &isSmaller))
		{
			frame.fontSizePx = *parsed;
			if(isSmaller)
			{
				stripSpanStyleProp(frame.attrs, u"font-size"_s);
				setAttr(frame.attrs, u"font-size"_s, formatSvgNumber(frame.fontSizePx));
			}
			else if(!styleFs.has_value())
			{
				stripSpanStyleProp(frame.attrs, u"font-size"_s);
			}
		}
	}

	const std::optional<QString> styleShift = ownStyle.has_value() ? findStyleProperty(*ownStyle, u"baseline-shift"_s) : std::nullopt;
	const std::optional<QString> attrShift = findXmlAttr(ownAttrs, u"baseline-shift"_s);
	const std::optional<QString> ownShift = styleShift.has_value() ? styleShift : attrShift;
	double yDelta = 0.0;
	if(ownShift.has_value())
	{
		const QString trimmedShift = ownShift->trimmed();
		if(trimmedShift.compare(u"sub"_s, Qt::CaseInsensitive) == 0)
		{
			yDelta = SubBaselineShiftRatio * parentFontSize;
		}
		else if(trimmedShift.compare(u"super"_s, Qt::CaseInsensitive) == 0)
		{
			yDelta = -SuperBaselineShiftRatio * parentFontSize;
		}
	}
	frame.yOffset = parentYOffset + yDelta;
	removeAttr(frame.attrs, u"baseline-shift"_s);
	stripSpanStyleProp(frame.attrs, u"baseline-shift"_s);
}

TextSpan makeTextSpan(const QString& text, const SpanStackFrame& frame)
{
	const std::optional<QString> weight = resolveSpanStyleProp(frame.attrs, u"font-weight"_s);
	const std::optional<QString> fontStyle = resolveSpanStyleProp(frame.attrs, u"font-style"_s);
	return TextSpan{
		text,
		frame.attrs,
		frame.fontSizePx,
		weight.has_value() && isBoldFontWeight(*weight),
		fontStyle.has_value() && isItalicFontStyle(*fontStyle),
		frame.yOffset,
	};
}

QString emitSingleSpanLine(const VisualLine& line)
{
	const TextSpan& span = line.spans.front();
	QList<SvgAttr> outAttrs = span.attrs;
	if(!line.baseX.isEmpty() && !findAttr(outAttrs, u"x"_s).has_value())
	{
		setAttr(outAttrs, u"x"_s, line.baseX);
	}
	if(span.yOffset != 0.0)
	{
		if(const std::optional<double> baseYNum = parseSvgCoordPx(line.baseY))
		{
			setAttr(outAttrs, u"y"_s, formatSvgNumber(*baseYNum + span.yOffset));
		}
	}
	else if(!line.baseY.isEmpty() && !findAttr(outAttrs, u"y"_s).has_value())
	{
		setAttr(outAttrs, u"y"_s, line.baseY);
	}
	return u"<text%1>%2</text>"_s.arg(serializeAttrs(outAttrs), escapeXmlText(span.text));
}

QString emitFallbackMultiSpanLine(const VisualLine& line)
{
	QList<SvgAttr> outerAttrs = line.baseAttrs;
	if(!line.baseX.isEmpty())
	{
		setAttr(outerAttrs, u"x"_s, line.baseX);
	}
	if(!line.baseY.isEmpty())
	{
		setAttr(outerAttrs, u"y"_s, line.baseY);
	}
	removeAttr(outerAttrs, u"baseline-shift"_s);
	stripSpanStyleProp(outerAttrs, u"baseline-shift"_s);
	QString inner;
	for(const TextSpan& span : line.spans)
	{
		QList<SvgAttr> innerAttrs = span.attrs;
		removeAttr(innerAttrs, u"x"_s);
		removeAttr(innerAttrs, u"y"_s);
		inner += u"<tspan%1>%2</tspan>"_s.arg(serializeAttrs(innerAttrs), escapeXmlText(span.text));
	}
	return u"<text%1>%2</text>"_s.arg(serializeAttrs(outerAttrs), inner);
}

QString emitMultiSpanLine(const VisualLine& line, const QString& defaultFontFamily)
{
	const std::optional<double> baseXNum = parseSvgCoordPx(line.baseX);
	if(qGuiApp == nullptr || !baseXNum.has_value())
	{
		return emitFallbackMultiSpanLine(line);
	}

	QList<double> widths;
	widths.reserve(line.spans.size());
	double totalW = 0.0;
	for(const TextSpan& span : line.spans)
	{
		const std::optional<QString> fontAttr = resolveSpanStyleProp(span.attrs, u"font-family"_s);
		const QStringList families = parseFontFamilies(fontAttr.has_value() ? *fontAttr : defaultFontFamily);
		const double w = measureTextWidth(span.text, families, span.fontSizePx, span.bold, span.italic);
		widths.push_back(w);
		totalW += w;
	}

	double cursorX = *baseXNum;
	if(const std::optional<QString> anchor = resolveSpanStyleProp(line.spans.front().attrs, u"text-anchor"_s))
	{
		const QString trimmedAnchor = anchor->trimmed();
		if(trimmedAnchor.compare(u"middle"_s, Qt::CaseInsensitive) == 0)
		{
			cursorX -= totalW / HalfDivisor;
		}
		else if(trimmedAnchor.compare(u"end"_s, Qt::CaseInsensitive) == 0)
		{
			cursorX -= totalW;
		}
	}

	const std::optional<double> baseYNum = parseSvgCoordPx(line.baseY);
	QString out;
	for(qsizetype i = 0; i < line.spans.size(); ++i)
	{
		const TextSpan& span = line.spans.at(i);
		QList<SvgAttr> outAttrs = span.attrs;
		setAttr(outAttrs, u"x"_s, formatSvgNumber(cursorX));
		if(baseYNum.has_value())
		{
			setAttr(outAttrs, u"y"_s, formatSvgNumber(*baseYNum + span.yOffset));
		}
		else if(!line.baseY.isEmpty())
		{
			setAttr(outAttrs, u"y"_s, line.baseY);
		}
		setAttr(outAttrs, u"text-anchor"_s, u"start"_s);
		stripSpanStyleProp(outAttrs, u"text-anchor"_s);
		if(!span.text.isEmpty()
		   && (span.text.front().isSpace() || span.text.back().isSpace())
		   && !findAttr(outAttrs, u"xml:space"_s).has_value())
		{
			setAttr(outAttrs, u"xml:space"_s, u"preserve"_s);
		}
		out += u"<text%1>%2</text>"_s.arg(serializeAttrs(outAttrs), escapeXmlText(span.text));
		cursorX += widths.at(i);
	}
	return out;
}

QString expandTextBlockWithTspans(const QString& block, double inheritedFontSize, const QString& inheritedFontFamily)
{
	if(!block.contains(u"<tspan"_s, Qt::CaseInsensitive))
	{
		return block;
	}
	QXmlStreamReader xml(block);
	QList<SpanStackFrame> stack;
	QList<VisualLine> lines;
	QString rootX;
	QString rootY;
	QList<SvgAttr> rootAttrs;
	bool seenRoot = false;
	bool xmlSpacePreserve = false;

	while(!xml.atEnd())
	{
		const QXmlStreamReader::TokenType token = xml.readNext();
		if(token == QXmlStreamReader::StartElement)
		{
			if(stack.isEmpty())
			{
				if(xml.name() != u"text"_s)
				{
					return block;
				}
				SpanStackFrame rootFrame;
				rootFrame.attrs = mergeAttributes({}, xml.attributes());
				applySpanFontAndBaseline(rootFrame, xml.attributes(), inheritedFontSize, 0.0);
				rootX = findAttr(rootFrame.attrs, u"x"_s).value_or(QString{});
				rootY = findAttr(rootFrame.attrs, u"y"_s).value_or(QString{});
				rootAttrs = rootFrame.attrs;
				seenRoot = true;
				xmlSpacePreserve = findAttr(rootFrame.attrs, u"xml:space"_s) == u"preserve"_s;
				stack.push_back(std::move(rootFrame));
				continue;
			}
			if(xml.name() != u"tspan"_s)
			{
				return block;
			}
			const SpanStackFrame& parentFrame = stack.back();
			SpanStackFrame childFrame;
			childFrame.attrs = mergeAttributes(parentFrame.attrs, xml.attributes());
			applySpanFontAndBaseline(childFrame, xml.attributes(), parentFrame.fontSizePx, parentFrame.yOffset);
			const std::optional<QString> ownX = findXmlAttr(xml.attributes(), u"x"_s);
			const std::optional<QString> ownY = findXmlAttr(xml.attributes(), u"y"_s);
			if(ownX.has_value() || ownY.has_value() || lines.isEmpty())
			{
				VisualLine line;
				line.baseX = ownX.has_value() ? *ownX : findAttr(parentFrame.attrs, u"x"_s).value_or(rootX);
				line.baseY = ownY.has_value() ? *ownY : findAttr(parentFrame.attrs, u"y"_s).value_or(rootY);
				line.baseAttrs = parentFrame.attrs;
				lines.push_back(std::move(line));
			}
			stack.push_back(std::move(childFrame));
		}
		else if(token == QXmlStreamReader::EndElement)
		{
			if(!stack.isEmpty())
			{
				stack.pop_back();
			}
		}
		else if(token == QXmlStreamReader::Characters)
		{
			if(stack.isEmpty())
			{
				continue;
			}
			const QString chars = xml.text().toString();
			if(stack.size() == 1)
			{
				const bool whitespaceOnly = chars.trimmed().isEmpty();
				const bool keepSpace = xmlSpacePreserve && !chars.contains(u'\n') && !chars.contains(u'\r');
				if(whitespaceOnly && !keepSpace)
				{
					continue;
				}
			}
			if(lines.isEmpty())
			{
				lines.push_back(VisualLine{rootX, rootY, stack.front().attrs, {}});
			}
			lines.back().spans.push_back(makeTextSpan(chars, stack.back()));
		}
	}
	if(xml.hasError() || !seenRoot)
	{
		return block;
	}
	QString out;
	for(const VisualLine& line : lines)
	{
		if(line.spans.isEmpty())
		{
			continue;
		}
		out += (line.spans.size() == 1) ? emitSingleSpanLine(line) : emitMultiSpanLine(line, inheritedFontFamily);
	}
	return out.isEmpty() ? u"<text%1></text>"_s.arg(serializeAttrs(rootAttrs)) : out;
}

struct SvgFontContext
{
	QString tagName;
	double fontSizePx = static_cast<double>(DefaultFontSize);
	QString fontFamily;
};

SvgFontContext pushSvgFontContext(const QString& openTag, const QString& tagName, const SvgFontContext& parent)
{
	SvgFontContext next{tagName, parent.fontSizePx, parent.fontFamily};
	QString probe = openTag;
	if(probe.endsWith(u'>'))
	{
		probe.chop(1);
		probe += u"/>"_s;
	}
	QXmlStreamReader xml(probe);
	xml.setNamespaceProcessing(false);
	if(!xml.readNextStartElement())
	{
		return next;
	}
	const QXmlStreamAttributes attrs = xml.attributes();
	const std::optional<QString> style = findXmlAttr(attrs, u"style"_s);
	const std::optional<QString> styleFs = style.has_value() ? findStyleProperty(*style, u"font-size"_s) : std::nullopt;
	const std::optional<QString> attrFs = findXmlAttr(attrs, u"font-size"_s);
	if(const std::optional<QString> ownFs = styleFs.has_value() ? styleFs : attrFs)
	{
		if(const std::optional<double> parsedFs = parseFontSizeValue(*ownFs, parent.fontSizePx))
		{
			next.fontSizePx = *parsedFs;
		}
	}
	const std::optional<QString> styleFf = style.has_value() ? findStyleProperty(*style, u"font-family"_s) : std::nullopt;
	const std::optional<QString> attrFf = findXmlAttr(attrs, u"font-family"_s);
	if(const std::optional<QString> ownFf = styleFf.has_value() ? styleFf : attrFf)
	{
		const QString trimmedFf = ownFf->trimmed();
		if(!trimmedFf.isEmpty())
		{
			next.fontFamily = trimmedFf;
		}
	}
	return next;
}

QString expandTspansInSvg(const QString& svg, const QString& defaultFontFamily)
{
	static const QRegularExpression reSvgWalk(
		uR"((<!--.*?-->)|(<text\b(?:[^>"'/]|/(?!>)|"[^"]*"|'[^']*')*>.*?</text>)|(<(svg|g)\b(?:[^>"'/]|/(?!>)|"[^"]*"|'[^']*')*>)|(</(svg|g)\s*>))"_s,
		QRegularExpression::DotMatchesEverythingOption);
	QList<SvgFontContext> fontStack;
	fontStack.push_back(SvgFontContext{{}, static_cast<double>(DefaultFontSize), defaultFontFamily});

	return replaceWith(svg, reSvgWalk, [&fontStack](const QRegularExpressionMatch& match) {
		if(!match.captured(1).isNull())
		{
			return match.captured(0);
		}
		if(!match.captured(2).isNull())
		{
			const SvgFontContext& current = fontStack.back();
			return expandTextBlockWithTspans(match.captured(2), current.fontSizePx, current.fontFamily);
		}
		if(!match.captured(3).isNull())
		{
			fontStack.push_back(pushSvgFontContext(match.captured(3), match.captured(4), fontStack.back()));
			return match.captured(3);
		}
		const QString closeName = match.captured(6);
		for(qsizetype i = fontStack.size() - 1; i >= 1; --i)
		{
			if(fontStack.at(i).tagName == closeName)
			{
				fontStack.resize(i);
				break;
			}
		}
		return match.captured(0);
	});
}

QString resolveCurrentColor(const QString& svg, const QString& fg)
{
	const QString trimmedFg = fg.trimmed();
	if(trimmedFg.isEmpty())
	{
		return svg;
	}
	static const QRegularExpression reSvgTag(
		uR"((<!--.*?-->)|(<[a-zA-Z](?:[^>"']|"[^"]*"|'[^']*')*>))"_s,
		QRegularExpression::DotMatchesEverythingOption);
	static const QRegularExpression reCurrentColorAttr(
		uR"((\s(?:stroke|fill)\s*=\s*)(?:"\s*currentColor\s*"|'\s*currentColor\s*'))"_s,
		QRegularExpression::CaseInsensitiveOption);
	static const QRegularExpression reStyleAttr(
		uR"RE((\sstyle\s*=\s*)(?:"([^"]*)"|'([^']*)'))RE"_s,
		QRegularExpression::CaseInsensitiveOption);
	static const QRegularExpression reStyleCurrentColor(
		uR"(((?:^|;)\s*(?:stroke|fill)\s*:\s*)currentColor(?=\s*(?:;|$)))"_s,
		QRegularExpression::CaseInsensitiveOption);

	const QString escapedFg = escapeXmlAttr(trimmedFg);
	return replaceWith(svg, reSvgTag, [&escapedFg](const QRegularExpressionMatch& tagMatch) {
		if(!tagMatch.captured(1).isNull())
		{
			return tagMatch.captured(0);
		}
		const QString attrResolved = replaceWith(
			tagMatch.captured(2), reCurrentColorAttr, [&escapedFg](const QRegularExpressionMatch& match) {
				return u"%1\"%2\""_s.arg(match.captured(1), escapedFg);
			});
		return replaceWith(attrResolved, reStyleAttr, [&escapedFg](const QRegularExpressionMatch& match) {
			const bool isDoubleQuoted = !match.captured(2).isNull();
			const QString quote = isDoubleQuoted ? u"\""_s : u"'"_s;
			const QString rawStyle = isDoubleQuoted ? match.captured(2) : match.captured(3);
			QString styleFg = escapedFg;
			if(!isDoubleQuoted)
			{
				styleFg.replace(u'\'', u"&apos;"_s);
			}
			const QString replaced = replaceWith(rawStyle, reStyleCurrentColor, [&styleFg](const QRegularExpressionMatch& propMatch) {
				return u"%1%2"_s.arg(propMatch.captured(1), styleFg);
			});
			return u"%1%2%3%2"_s.arg(match.captured(1), quote, replaced);
		});
	});
}

QString stripRootFontShorthand(const QString& attrs)
{
	static const QRegularExpression reRootStyleAttr(
		uR"RE((\s)style\s*=\s*(?:"([^"]*)"|'([^']*)'))RE"_s,
		QRegularExpression::CaseInsensitiveOption);
	static const QRegularExpression reFontShorthand(
		u"(?:^|;)\\s*font\\s*:[^;]*"_s,
		QRegularExpression::CaseInsensitiveOption);

	return replaceWith(attrs, reRootStyleAttr, [](const QRegularExpressionMatch& match) {
		const QString ws = match.captured(1);
		const bool isDoubleQuoted = !match.captured(2).isNull();
		const QString quote = isDoubleQuoted ? u"\""_s : u"'"_s;
		QString rawStyle = isDoubleQuoted ? match.captured(2) : match.captured(3);
		rawStyle.replace(reFontShorthand, QString{});
		const QString cleaned = cleanCssDeclarations(rawStyle);
		return cleaned.isEmpty() ? QString{} : u"%1style=%2%3%2"_s.arg(ws, quote, cleaned);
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
	QString nextAttrs = stripRootFontShorthand(match.captured(1));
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
	else if(const std::optional<QRectF> backdrop = parseSvgBackdropRect(nextAttrs);
	        backdrop.has_value() && !bg.trimmed().isEmpty())
	{
		replacement = u"<svg%1><rect x=\"%2\" y=\"%3\" width=\"%4\" height=\"%5\" fill=\"%6\" />"_s.arg(
			nextAttrs,
			formatSvgNumber(backdrop->x()),
			formatSvgNumber(backdrop->y()),
			formatSvgNumber(backdrop->width()),
			formatSvgNumber(backdrop->height()),
			escapeXmlAttr(bg));
	}
	else
	{
		replacement = u"<svg%1>"_s.arg(nextAttrs);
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
	state.measurer = std::make_unique<QtTextMeasurer>();
	QJSEngine::setObjectOwnership(state.measurer.get(), QJSEngine::CppOwnership);
	state.measurerJs = state.engine->newQObject(state.measurer.get());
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
(function(global) {
	var typedArraySort = function(comparefn) {
		if (this == null) {
			throw new TypeError('%TypedArray%.prototype.sort called on null or undefined');
		}
		if (comparefn !== undefined && typeof comparefn !== 'function') {
			throw new TypeError('The comparison function must be either a function or undefined');
		}
		var len = this.length >>> 0;
		if (len <= 1) { return this; }
		var vals = new Array(len);
		for (var i = 0; i < len; ++i) { vals[i] = this[i]; }
		if (comparefn === undefined) {
			vals.sort(function(a, b) {
				if (a !== a && b !== b) { return 0; }
				if (a !== a) { return 1; }
				if (b !== b) { return -1; }
				if (a < b) { return -1; }
				if (a > b) { return 1; }
				if (a === 0 && b === 0) {
					var invA = 1 / a;
					var invB = 1 / b;
					if (invA === invB) { return 0; }
					return invA < invB ? -1 : 1;
				}
				return 0;
			});
			for (var j = 0; j < len; ++j) { this[j] = vals[j]; }
		} else {
			var idx = new Array(len);
			for (var k = 0; k < len; ++k) { idx[k] = k; }
			idx.sort(function(a, b) {
				var c = Number(comparefn(vals[a], vals[b]));
				return (c === 0 || c !== c) ? (a - b) : c;
			});
			for (var m = 0; m < len; ++m) { this[m] = vals[idx[m]]; }
		}
		return this;
	};
	var installSort = function(proto) {
		if (proto && typeof proto.sort !== 'function') {
			Object.defineProperty(proto, 'sort', {
				value: typedArraySort,
				writable: true,
				enumerable: false,
				configurable: true
			});
		}
	};
	if (typeof Int8Array === 'function' && Int8Array.prototype) {
		var intrinsicProto = Object.getPrototypeOf(Int8Array.prototype);
		if (intrinsicProto && intrinsicProto !== Object.prototype) {
			installSort(intrinsicProto);
		}
	}
	var names = [
		'Int8Array', 'Uint8Array', 'Uint8ClampedArray',
		'Int16Array', 'Uint16Array', 'Int32Array',
		'Uint32Array', 'Float32Array', 'Float64Array'
	];
	for (var n = 0; n < names.length; ++n) {
		var ctor = global[names[n]];
		if (typeof ctor === 'function' && ctor.prototype) {
			installSort(ctor.prototype);
		}
	}
})(typeof globalThis !== 'undefined' ? globalThis : this);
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

	const QString trimmedFontFamily = theme.fontFamily.trimmed();
	const QString trimmedFontMono = theme.fontFamilyMono.trimmed();
	const QString effectiveFontFamily = trimmedFontFamily.isEmpty() ? DefaultFontFamily : trimmedFontFamily;
	const QString effectiveFontMono = trimmedFontMono.isEmpty() ? DefaultFontMono : trimmedFontMono;

	QJSValue options = state.engine->newObject();
	if(!trimmedFontFamily.isEmpty())
	{
		options.setProperty(u"fontFamily"_s, trimmedFontFamily);
	}
	if(!trimmedFontMono.isEmpty())
	{
		options.setProperty(u"fontFamilyMono"_s, trimmedFontMono);
	}
	options.setProperty(u"fontSize"_s, DefaultFontSize);
	if(qGuiApp != nullptr && state.measurer != nullptr && state.measurerJs.isObject())
	{
		state.measurer->setFontFamilies(effectiveFontFamily, effectiveFontMono);
		options.setProperty(u"measurer"_s, state.measurerJs);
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

constexpr qsizetype MaxMermaidExportBytes = 2 * 1024 * 1024;
constexpr qsizetype MaxMermaidExportElements = 16384;
constexpr int MaxMermaidExportDepth = 64;
constexpr qsizetype MaxMermaidExportAttrs = 64;
constexpr qsizetype MaxMermaidExportPathBytes = 256 * 1024;
constexpr qsizetype MaxMermaidExportIdLength = 128;
constexpr double MaxMermaidExportCoord = 1e7;

const QString SvgNamespaceUri = u"http://www.w3.org/2000/svg"_s;
const QString XmlNamespaceUri = u"http://www.w3.org/XML/1998/namespace"_s;

bool isExportAsciiLetter(QChar ch)
{
	const char16_t u = ch.unicode();
	return (u >= u'a' && u <= u'z') || (u >= u'A' && u <= u'Z');
}

bool isExportAsciiDigit(QChar ch)
{
	const char16_t u = ch.unicode();
	return u >= u'0' && u <= u'9';
}

bool isExportHexDigit(QChar ch)
{
	const char16_t u = ch.unicode();
	return (u >= u'0' && u <= u'9') || (u >= u'a' && u <= u'f') || (u >= u'A' && u <= u'F');
}

bool hasForbiddenExportCodeUnits(QStringView text)
{
	const qsizetype len = text.size();
	for(qsizetype i = 0; i < len; ++i)
	{
		const QChar ch = text.at(i);
		if(ch.unicode() == 0)
		{
			return true;
		}
		if(ch.isHighSurrogate())
		{
			if(i + 1 >= len || !text.at(i + 1).isLowSurrogate())
			{
				return true;
			}
			++i;
		}
		else if(ch.isLowSurrogate())
		{
			return true;
		}
	}
	return false;
}

bool containsForbiddenExportMarkup(QStringView text)
{
	return text.contains(u"<!DOCTYPE"_s, Qt::CaseInsensitive)
		|| text.contains(u"<!ENTITY"_s, Qt::CaseInsensitive)
		|| text.contains(u"<?xml-stylesheet"_s, Qt::CaseInsensitive);
}

bool isAllowedExportElement(QStringView name)
{
	return name == u"svg" || name == u"g" || name == u"defs" || name == u"title" || name == u"desc"
		|| name == u"rect" || name == u"circle" || name == u"ellipse"
		|| name == u"line" || name == u"polyline" || name == u"polygon" || name == u"path"
		|| name == u"text" || name == u"tspan"
		|| name == u"linearGradient" || name == u"radialGradient" || name == u"stop"
		|| name == u"marker" || name == u"clipPath";
}

bool isValidExportId(QStringView id)
{
	if(id.isEmpty() || id.size() > MaxMermaidExportIdLength)
	{
		return false;
	}
	const QChar first = id.at(0);
	if(!isExportAsciiLetter(first) && first != u'_')
	{
		return false;
	}
	for(qsizetype i = 1; i < id.size(); ++i)
	{
		const QChar ch = id.at(i);
		if(!isExportAsciiLetter(ch) && !isExportAsciiDigit(ch) && ch != u'_' && ch != u'-' && ch != u'.')
		{
			return false;
		}
	}
	return true;
}

std::optional<double> parseExportNumber(QStringView raw, double maxAbs = MaxMermaidExportCoord)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 64)
	{
		return std::nullopt;
	}
	qsizetype i = 0;
	if(s.at(i) == u'+' || s.at(i) == u'-')
	{
		++i;
	}
	bool hasInt = false;
	while(i < s.size() && isExportAsciiDigit(s.at(i)))
	{
		hasInt = true;
		++i;
	}
	bool hasFrac = false;
	if(i < s.size() && s.at(i) == u'.')
	{
		++i;
		while(i < s.size() && isExportAsciiDigit(s.at(i)))
		{
			hasFrac = true;
			++i;
		}
	}
	if(!hasInt && !hasFrac)
	{
		return std::nullopt;
	}
	if(i < s.size() && (s.at(i) == u'e' || s.at(i) == u'E'))
	{
		++i;
		if(i < s.size() && (s.at(i) == u'+' || s.at(i) == u'-'))
		{
			++i;
		}
		bool hasExp = false;
		while(i < s.size() && isExportAsciiDigit(s.at(i)))
		{
			hasExp = true;
			++i;
		}
		if(!hasExp)
		{
			return std::nullopt;
		}
	}
	if(i != s.size())
	{
		return std::nullopt;
	}
	bool ok = false;
	const double val = s.toDouble(&ok);
	if(!ok || !std::isfinite(val) || std::abs(val) > maxAbs)
	{
		return std::nullopt;
	}
	return val;
}

bool isSafeExportLength(QStringView raw, bool allowPercent, bool allowNegative, bool allowEm = false)
{
	QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 64)
	{
		return false;
	}
	if(s.endsWith(u"px"_s, Qt::CaseInsensitive))
	{
		s = s.chopped(2);
	}
	else if(allowPercent && s.endsWith(u'%'))
	{
		s = s.chopped(1);
	}
	else if(allowEm && s.endsWith(u"rem"_s, Qt::CaseInsensitive))
	{
		s = s.chopped(3);
	}
	else if(allowEm && s.endsWith(u"em"_s, Qt::CaseInsensitive))
	{
		s = s.chopped(2);
	}
	const auto num = parseExportNumber(s);
	return num.has_value() && (allowNegative || *num >= 0.0);
}

bool isSafeExportNumberList(QStringView raw, qsizetype minCount, qsizetype maxCount, bool allowNegative = true)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > MaxMermaidExportPathBytes)
	{
		return false;
	}
	qsizetype count = 0;
	qsizetype pos = 0;
	while(pos < s.size())
	{
		while(pos < s.size() && (s.at(pos).isSpace() || s.at(pos) == u','))
		{
			++pos;
		}
		if(pos >= s.size())
		{
			break;
		}
		const qsizetype start = pos;
		while(pos < s.size() && !s.at(pos).isSpace() && s.at(pos) != u',')
		{
			++pos;
		}
		const auto num = parseExportNumber(s.sliced(start, pos - start));
		if(!num.has_value() || (!allowNegative && *num < 0.0))
		{
			return false;
		}
		++count;
		if(count > maxCount)
		{
			return false;
		}
	}
	return count >= minCount;
}

bool isSafeExportOpacity(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty())
	{
		return false;
	}
	if(s.endsWith(u'%'))
	{
		const auto pct = parseExportNumber(s.chopped(1), 100.0);
		return pct.has_value() && *pct >= 0.0 && *pct <= 100.0;
	}
	const auto val = parseExportNumber(s, 1.0);
	return val.has_value() && *val >= 0.0 && *val <= 1.0;
}

std::optional<QString> extractLocalUrlId(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.size() < 6 || !s.startsWith(u"url("_s, Qt::CaseInsensitive) || !s.endsWith(u')'))
	{
		return std::nullopt;
	}
	QStringView inner = s.sliced(4, s.size() - 5).trimmed();
	if(inner.size() >= 2)
	{
		const QChar first = inner.front();
		const QChar last = inner.back();
		if((first == u'"' && last == u'"') || (first == u'\'' && last == u'\''))
		{
			inner = inner.sliced(1, inner.size() - 2).trimmed();
		}
	}
	if(!inner.startsWith(u'#'))
	{
		return std::nullopt;
	}
	const QStringView id = inner.sliced(1);
	if(!isValidExportId(id))
	{
		return std::nullopt;
	}
	return id.toString();
}

bool isSafeRgbFunc(QStringView raw)
{
	const QStringView s = raw.trimmed();
	const bool isRgba = s.startsWith(u"rgba("_s, Qt::CaseInsensitive);
	const bool isRgb = !isRgba && s.startsWith(u"rgb("_s, Qt::CaseInsensitive);
	if((!isRgb && !isRgba) || !s.endsWith(u')'))
	{
		return false;
	}
	const qsizetype prefixLen = isRgba ? 5 : 4;
	const QStringView inner = s.sliced(prefixLen, s.size() - prefixLen - 1).trimmed();
	if(inner.isEmpty() || inner.size() > 96)
	{
		return false;
	}
	qsizetype pos = 0;
	int tokens = 0;
	while(pos < inner.size())
	{
		while(pos < inner.size() && (inner.at(pos).isSpace() || inner.at(pos) == u',' || inner.at(pos) == u'/'))
		{
			++pos;
		}
		if(pos >= inner.size())
		{
			break;
		}
		const qsizetype start = pos;
		while(pos < inner.size() && !inner.at(pos).isSpace() && inner.at(pos) != u',' && inner.at(pos) != u'/')
		{
			++pos;
		}
		QStringView tok = inner.sliced(start, pos - start);
		if(tok.endsWith(u'%'))
		{
			tok = tok.chopped(1);
		}
		const auto v = parseExportNumber(tok, 255.0);
		if(!v.has_value() || *v < 0.0)
		{
			return false;
		}
		++tokens;
		if(tokens > 4)
		{
			return false;
		}
	}
	return tokens == 3 || tokens == 4;
}

bool isSafeColorOrPaint(QStringView raw, bool allowNone, bool allowUrl, QString& normalizedOut, std::optional<QString>& urlIdOut)
{
	urlIdOut.reset();
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 160)
	{
		return false;
	}
	if(allowNone && s.compare(u"none"_s, Qt::CaseInsensitive) == 0)
	{
		normalizedOut = u"none"_s;
		return true;
	}
	if(s.compare(u"transparent"_s, Qt::CaseInsensitive) == 0
	   || s.compare(u"currentColor"_s, Qt::CaseInsensitive) == 0)
	{
		normalizedOut = s.toString();
		return true;
	}
	if(s.startsWith(u'#'))
	{
		const QStringView hex = s.sliced(1);
		if(hex.size() != 3 && hex.size() != 4 && hex.size() != 6 && hex.size() != 8)
		{
			return false;
		}
		for(qsizetype i = 0; i < hex.size(); ++i)
		{
			if(!isExportHexDigit(hex.at(i)))
			{
				return false;
			}
		}
		normalizedOut = s.toString();
		return true;
	}
	if(isSafeRgbFunc(s))
	{
		normalizedOut = s.toString();
		return true;
	}
	if(allowUrl && s.startsWith(u"url("_s, Qt::CaseInsensitive))
	{
		const std::optional<QString> id = extractLocalUrlId(s);
		if(!id.has_value())
		{
			return false;
		}
		urlIdOut = *id;
		normalizedOut = u"url(#%1)"_s.arg(*id);
		return true;
	}
	// Named CSS color: strictly ASCII letters, 3..25 chars.
	if(s.size() >= 3 && s.size() <= 25)
	{
		bool allLetters = true;
		for(qsizetype i = 0; i < s.size(); ++i)
		{
			if(!isExportAsciiLetter(s.at(i)))
			{
				allLetters = false;
				break;
			}
		}
		if(allLetters)
		{
			normalizedOut = s.toString().toLower();
			return true;
		}
	}
	return false;
}

bool isSafeExportPathData(QStringView raw)
{
	if(raw.isEmpty() || raw.size() > MaxMermaidExportPathBytes)
	{
		return false;
	}
	for(qsizetype i = 0; i < raw.size(); ++i)
	{
		const QChar ch = raw.at(i);
		if(ch.isSpace() || isExportAsciiDigit(ch))
		{
			continue;
		}
		switch(ch.unicode())
		{
		case u'M': case u'm': case u'L': case u'l': case u'H': case u'h':
		case u'V': case u'v': case u'C': case u'c': case u'S': case u's':
		case u'Q': case u'q': case u'T': case u't': case u'A': case u'a':
		case u'Z': case u'z': case u'+': case u'-': case u'.': case u',':
		case u'e': case u'E':
			break;
		default:
			return false;
		}
	}
	return true;
}

bool isSafeExportTransform(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 2048)
	{
		return false;
	}
	qsizetype pos = 0;
	int ops = 0;
	while(pos < s.size())
	{
		while(pos < s.size() && (s.at(pos).isSpace() || s.at(pos) == u','))
		{
			++pos;
		}
		if(pos >= s.size())
		{
			break;
		}
		if(++ops > 32)
		{
			return false;
		}
		const qsizetype nameStart = pos;
		while(pos < s.size() && isExportAsciiLetter(s.at(pos)))
		{
			++pos;
		}
		const QStringView fn = s.sliced(nameStart, pos - nameStart);
		if(fn != u"translate" && fn != u"scale" && fn != u"rotate"
		   && fn != u"skewX" && fn != u"skewY" && fn != u"matrix")
		{
			return false;
		}
		while(pos < s.size() && s.at(pos).isSpace())
		{
			++pos;
		}
		if(pos >= s.size() || s.at(pos) != u'(')
		{
			return false;
		}
		++pos;
		const qsizetype closeParen = s.indexOf(u')', pos);
		if(closeParen < 0)
		{
			return false;
		}
		const QStringView args = s.sliced(pos, closeParen - pos);
		pos = closeParen + 1;
		if(!isSafeExportNumberList(args, 1, 6))
		{
			return false;
		}
	}
	return ops > 0;
}

bool isSafeExportFontFamily(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 512)
	{
		return false;
	}
	if(s.contains(u"/*"_s) || s.contains(u"*/"_s) || s.contains(u"url("_s, Qt::CaseInsensitive)
	   || s.contains(u"expression("_s, Qt::CaseInsensitive))
	{
		return false;
	}
	for(qsizetype i = 0; i < s.size(); ++i)
	{
		const QChar ch = s.at(i);
		const char16_t u = ch.unicode();
		if(u < 0x20 || u == 0x7F || ch == u';' || ch == u'{' || ch == u'}'
		   || ch == u'(' || ch == u')' || ch == u'<' || ch == u'>'
		   || ch == u'@' || ch == u'\\' || ch == u':')
		{
			return false;
		}
	}
	return true;
}

bool isSafeExportMetadataValue(QStringView raw)
{
	if(raw.size() > 512)
	{
		return false;
	}
	if(raw.contains(u"javascript:"_s, Qt::CaseInsensitive)
	   || raw.contains(u"url("_s, Qt::CaseInsensitive)
	   || raw.contains(u"expression("_s, Qt::CaseInsensitive))
	{
		return false;
	}
	for(qsizetype i = 0; i < raw.size(); ++i)
	{
		const char16_t u = raw.at(i).unicode();
		if(u < 0x20 || u == 0x7F || u == u'<' || u == u'>')
		{
			return false;
		}
	}
	return true;
}

bool isSafePreserveAspectRatio(QStringView raw)
{
	const QString simplified = raw.trimmed().toString().simplified();
	if(simplified == u"none"_s)
	{
		return true;
	}
	const QStringList parts = simplified.split(u' ', Qt::SkipEmptyParts);
	if(parts.isEmpty() || parts.size() > 2)
	{
		return false;
	}
	const QString& align = parts.at(0);
	const bool validAlign = align == u"xMinYMin"_s || align == u"xMidYMin"_s || align == u"xMaxYMin"_s
		|| align == u"xMinYMid"_s || align == u"xMidYMid"_s || align == u"xMaxYMid"_s
		|| align == u"xMinYMax"_s || align == u"xMidYMax"_s || align == u"xMaxYMax"_s;
	if(!validAlign)
	{
		return false;
	}
	return parts.size() == 1 || parts.at(1) == u"meet"_s || parts.at(1) == u"slice"_s;
}

enum class ExportRefKind
{
	PaintServer,
	Marker,
	ClipPath,
};

struct ExportIdRef
{
	QString id;
	ExportRefKind kind;
};

struct ExportNode
{
	bool isText = false;
	QString tag;
	QString text;
	QList<SvgAttr> attrs;
	QList<qsizetype> children;
};

bool validateExportPresentationAttr(const QString& name,
                                    QStringView rawVal,
                                    QList<SvgAttr>& outAttrs,
                                    QList<ExportIdRef>& refs)
{
	const QStringView v = rawVal.trimmed();
	if(v.isEmpty() || v.size() > 512)
	{
		return false;
	}
	if(name == u"fill"_s || name == u"stroke"_s)
	{
		QString norm;
		std::optional<QString> refId;
		if(!isSafeColorOrPaint(v, true, true, norm, refId))
		{
			return false;
		}
		if(refId.has_value())
		{
			refs.push_back(ExportIdRef{*refId, ExportRefKind::PaintServer});
		}
		setAttr(outAttrs, name, norm);
		return true;
	}
	if(name == u"color"_s || name == u"stop-color"_s)
	{
		QString norm;
		std::optional<QString> refId;
		if(!isSafeColorOrPaint(v, false, false, norm, refId))
		{
			return false;
		}
		setAttr(outAttrs, name, norm);
		return true;
	}
	if(name == u"opacity"_s || name == u"fill-opacity"_s || name == u"stroke-opacity"_s || name == u"stop-opacity"_s)
	{
		if(!isSafeExportOpacity(v))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"fill-rule"_s || name == u"clip-rule"_s)
	{
		if(v != u"nonzero" && v != u"evenodd")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"stroke-width"_s)
	{
		if(!isSafeExportLength(v, false, false))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"stroke-linecap"_s)
	{
		if(v != u"butt" && v != u"round" && v != u"square")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"stroke-linejoin"_s)
	{
		if(v != u"miter" && v != u"round" && v != u"bevel" && v != u"arcs" && v != u"miter-clip")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"stroke-miterlimit"_s)
	{
		const auto ml = parseExportNumber(v, 1000.0);
		if(!ml.has_value() || *ml < 1.0)
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"stroke-dasharray"_s)
	{
		if(v.compare(u"none"_s, Qt::CaseInsensitive) != 0 && !isSafeExportNumberList(v, 1, 64, false))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"stroke-dashoffset"_s)
	{
		if(!isSafeExportLength(v, true, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"marker-start"_s || name == u"marker-mid"_s || name == u"marker-end"_s)
	{
		if(v.compare(u"none"_s, Qt::CaseInsensitive) == 0)
		{
			setAttr(outAttrs, name, u"none"_s);
			return true;
		}
		const std::optional<QString> id = extractLocalUrlId(v);
		if(!id.has_value())
		{
			return false;
		}
		refs.push_back(ExportIdRef{*id, ExportRefKind::Marker});
		setAttr(outAttrs, name, u"url(#%1)"_s.arg(*id));
		return true;
	}
	if(name == u"clip-path"_s)
	{
		if(v.compare(u"none"_s, Qt::CaseInsensitive) == 0)
		{
			setAttr(outAttrs, name, u"none"_s);
			return true;
		}
		const std::optional<QString> id = extractLocalUrlId(v);
		if(!id.has_value())
		{
			return false;
		}
		refs.push_back(ExportIdRef{*id, ExportRefKind::ClipPath});
		setAttr(outAttrs, name, u"url(#%1)"_s.arg(*id));
		return true;
	}
	if(name == u"font-family"_s)
	{
		if(!isSafeExportFontFamily(v))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"font-size"_s)
	{
		if(!isSafeExportLength(v, true, false, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"font-weight"_s)
	{
		const QString lower = v.toString().toLower();
		bool ok = false;
		const int weight = lower.toInt(&ok);
		if(lower != u"normal"_s && lower != u"bold"_s && lower != u"bolder"_s && lower != u"lighter"_s
		   && !(ok && weight >= 1 && weight <= 1000))
		{
			return false;
		}
		setAttr(outAttrs, name, lower);
		return true;
	}
	if(name == u"font-style"_s)
	{
		const QString lower = v.toString().toLower();
		if(lower != u"normal"_s && lower != u"italic"_s && lower != u"oblique"_s)
		{
			return false;
		}
		setAttr(outAttrs, name, lower);
		return true;
	}
	if(name == u"text-anchor"_s)
	{
		if(v != u"start" && v != u"middle" && v != u"end")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"dominant-baseline"_s || name == u"alignment-baseline"_s)
	{
		if(v != u"auto" && v != u"middle" && v != u"central" && v != u"hanging"
		   && v != u"alphabetic" && v != u"text-before-edge" && v != u"text-after-edge"
		   && v != u"ideographic" && v != u"mathematical" && v != u"baseline")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"text-decoration"_s)
	{
		const QString lower = v.toString().toLower();
		if(lower != u"none"_s && lower != u"underline"_s && lower != u"line-through"_s && lower != u"overline"_s)
		{
			return false;
		}
		setAttr(outAttrs, name, lower);
		return true;
	}
	if(name == u"letter-spacing"_s || name == u"word-spacing"_s)
	{
		if(v.compare(u"normal"_s, Qt::CaseInsensitive) != 0 && !isSafeExportLength(v, false, true, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"direction"_s)
	{
		if(v != u"ltr" && v != u"rtl")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"visibility"_s)
	{
		if(v != u"visible" && v != u"hidden" && v != u"collapse")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"display"_s)
	{
		if(v != u"none" && v != u"inline" && v != u"block")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"overflow"_s)
	{
		if(v != u"visible" && v != u"hidden" && v != u"auto" && v != u"scroll")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"vector-effect"_s)
	{
		if(v != u"none" && v != u"non-scaling-stroke")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"shape-rendering"_s)
	{
		if(v != u"auto" && v != u"optimizeSpeed" && v != u"crispEdges" && v != u"geometricPrecision")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"paint-order"_s)
	{
		const QStringList parts = v.toString().simplified().split(u' ', Qt::SkipEmptyParts);
		if(parts.isEmpty() || parts.size() > 3)
		{
			return false;
		}
		for(const QString& part : parts)
		{
			if(part != u"normal"_s && part != u"fill"_s && part != u"stroke"_s && part != u"markers"_s)
			{
				return false;
			}
		}
		setAttr(outAttrs, name, parts.join(u' '));
		return true;
	}
	if(name == u"rx"_s || name == u"ry"_s)
	{
		if(!isSafeExportLength(v, true, false))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	return false;
}

bool parseExportInlineStyle(QStringView rawStyle,
                            const QString& tag,
                            QList<SvgAttr>& outAttrs,
                            QList<ExportIdRef>& refs)
{
	if(rawStyle.size() > 4096)
	{
		return false;
	}
	if(rawStyle.contains(u"/*"_s) || rawStyle.contains(u"*/"_s)
	   || rawStyle.contains(u'\\') || rawStyle.contains(u'@')
	   || rawStyle.contains(u"!important"_s, Qt::CaseInsensitive)
	   || rawStyle.contains(u"expression("_s, Qt::CaseInsensitive)
	   || rawStyle.contains(u"javascript:"_s, Qt::CaseInsensitive)
	   || rawStyle.contains(u"var("_s, Qt::CaseInsensitive))
	{
		return false;
	}

	const qsizetype len = rawStyle.size();
	qsizetype pos = 0;
	while(pos < len)
	{
		const qsizetype start = pos;
		QChar quote{};
		while(pos < len)
		{
			const QChar ch = rawStyle.at(pos);
			if(quote.isNull())
			{
				if(ch == u'\'' || ch == u'"')
				{
					quote = ch;
				}
				else if(ch == u';')
				{
					break;
				}
				else if(ch == u'{' || ch == u'}')
				{
					return false;
				}
			}
			else if(ch == quote)
			{
				quote = QChar{};
			}
			++pos;
		}
		if(!quote.isNull())
		{
			return false;
		}
		const QStringView decl = rawStyle.sliced(start, pos - start).trimmed();
		if(pos < len && rawStyle.at(pos) == u';')
		{
			++pos;
		}
		if(decl.isEmpty())
		{
			continue;
		}
		const qsizetype colon = decl.indexOf(u':');
		if(colon <= 0)
		{
			return false;
		}
		const QString prop = decl.sliced(0, colon).trimmed().toString().toLower();
		const QStringView val = decl.sliced(colon + 1).trimmed();
		if(val.isEmpty())
		{
			return false;
		}
		// Benign browser layout hints emitted by pele on <svg> or diagram elements: validate and omit.
		if(prop == u"max-width"_s || prop == u"max-height"_s)
		{
			if(val != u"none" && !isSafeExportLength(val, true, false))
			{
				return false;
			}
			continue;
		}
		if((prop == u"width"_s || prop == u"height"_s) && tag == u"svg"_s)
		{
			if(val != u"auto" && !isSafeExportLength(val, true, false))
			{
				return false;
			}
			continue;
		}
		if(prop == u"text-transform"_s)
		{
			if(val != u"none" && val != u"uppercase" && val != u"lowercase" && val != u"capitalize")
			{
				return false;
			}
			continue;
		}
		if(prop == u"pointer-events"_s)
		{
			if(val != u"none" && val != u"auto" && val != u"all" && val != u"visiblePainted")
			{
				return false;
			}
			continue;
		}
		if(prop == u"user-select"_s)
		{
			if(val != u"none" && val != u"auto" && val != u"text")
			{
				return false;
			}
			continue;
		}
		if(prop == u"touch-action"_s)
		{
			if(val != u"none" && val != u"auto" && val != u"manipulation")
			{
				return false;
			}
			continue;
		}
		if(prop == u"cursor"_s)
		{
			if(val != u"default" && val != u"pointer" && val != u"auto")
			{
				return false;
			}
			continue;
		}
		if(prop == u"white-space"_s)
		{
			if(val != u"normal" && val != u"nowrap" && val != u"pre" && val != u"pre-wrap")
			{
				return false;
			}
			continue;
		}
		// Promote safe SVG presentation properties to standalone attributes.
		if(!validateExportPresentationAttr(prop, val, outAttrs, refs))
		{
			return false;
		}
	}
	return true;
}

bool validateExportGeometryAttr(const QString& tag,
                                const QString& name,
                                QStringView val,
                                QList<SvgAttr>& outAttrs)
{
	const QStringView v = val.trimmed();
	if(v.isEmpty())
	{
		return false;
	}
	if((tag == u"svg"_s || tag == u"marker"_s) && name == u"viewBox"_s)
	{
		if(!isSafeExportNumberList(v, 4, 4, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"svg"_s || tag == u"marker"_s) && name == u"preserveAspectRatio"_s)
	{
		if(!isSafePreserveAspectRatio(v))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString().simplified());
		return true;
	}
	if(tag == u"svg"_s && name == u"version"_s)
	{
		if(v != u"1.1" && v != u"1.2" && v != u"2.0")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"svg"_s || tag == u"rect"_s) && (name == u"width"_s || name == u"height"_s))
	{
		if(!isSafeExportLength(v, true, false))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"svg"_s || tag == u"rect"_s) && (name == u"x"_s || name == u"y"_s))
	{
		if(!isSafeExportLength(v, true, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(tag == u"circle"_s && (name == u"cx"_s || name == u"cy"_s || name == u"r"_s))
	{
		if(!isSafeExportLength(v, true, name != u"r"_s))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(tag == u"ellipse"_s && (name == u"cx"_s || name == u"cy"_s || name == u"rx"_s || name == u"ry"_s))
	{
		if(!isSafeExportLength(v, true, name == u"cx"_s || name == u"cy"_s))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"line"_s || tag == u"linearGradient"_s)
	   && (name == u"x1"_s || name == u"y1"_s || name == u"x2"_s || name == u"y2"_s))
	{
		if(!isSafeExportLength(v, true, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(tag == u"radialGradient"_s
	   && (name == u"cx"_s || name == u"cy"_s || name == u"r"_s || name == u"fx"_s || name == u"fy"_s || name == u"fr"_s))
	{
		if(!isSafeExportLength(v, true, name != u"r"_s && name != u"fr"_s))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"linearGradient"_s || tag == u"radialGradient"_s) && name == u"gradientUnits"_s)
	{
		if(v != u"userSpaceOnUse" && v != u"objectBoundingBox")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"linearGradient"_s || tag == u"radialGradient"_s) && name == u"gradientTransform"_s)
	{
		if(!isSafeExportTransform(v))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"linearGradient"_s || tag == u"radialGradient"_s) && name == u"spreadMethod"_s)
	{
		if(v != u"pad" && v != u"reflect" && v != u"repeat")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(tag == u"stop"_s && name == u"offset"_s)
	{
		if(!isSafeExportOpacity(v))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"polyline"_s || tag == u"polygon"_s) && name == u"points"_s)
	{
		if(!isSafeExportNumberList(v, 2, 16384, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(tag == u"path"_s && name == u"d"_s)
	{
		if(!isSafeExportPathData(v))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(tag == u"path"_s && name == u"pathLength"_s)
	{
		const auto pl = parseExportNumber(v);
		if(!pl.has_value() || *pl < 0.0)
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"text"_s || tag == u"tspan"_s)
	   && (name == u"x"_s || name == u"y"_s || name == u"dx"_s || name == u"dy"_s))
	{
		if(!isSafeExportLength(v, true, true, true) && !isSafeExportNumberList(v, 1, 256, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"text"_s || tag == u"tspan"_s) && name == u"textLength"_s)
	{
		if(!isSafeExportLength(v, true, false, true))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if((tag == u"text"_s || tag == u"tspan"_s) && name == u"lengthAdjust"_s)
	{
		if(v != u"spacing" && v != u"spacingAndGlyphs")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(tag == u"marker"_s)
	{
		if(name == u"refX"_s || name == u"refY"_s)
		{
			if(v != u"left" && v != u"center" && v != u"right"
			   && v != u"top" && v != u"bottom"
			   && !isSafeExportLength(v, false, true))
			{
				return false;
			}
			setAttr(outAttrs, name, v.toString());
			return true;
		}
		if(name == u"markerWidth"_s || name == u"markerHeight"_s)
		{
			if(!isSafeExportLength(v, false, false))
			{
				return false;
			}
			setAttr(outAttrs, name, v.toString());
			return true;
		}
		if(name == u"orient"_s)
		{
			if(v != u"auto" && v != u"auto-start-reverse")
			{
				QStringView num = v;
				if(num.endsWith(u"deg"_s, Qt::CaseInsensitive) || num.endsWith(u"rad"_s, Qt::CaseInsensitive))
				{
					num = num.chopped(3);
				}
				else if(num.endsWith(u"grad"_s, Qt::CaseInsensitive) || num.endsWith(u"turn"_s, Qt::CaseInsensitive))
				{
					num = num.chopped(4);
				}
				if(!parseExportNumber(num).has_value())
				{
					return false;
				}
			}
			setAttr(outAttrs, name, v.toString());
			return true;
		}
		if(name == u"markerUnits"_s)
		{
			if(v != u"strokeWidth" && v != u"userSpaceOnUse")
			{
				return false;
			}
			setAttr(outAttrs, name, v.toString());
			return true;
		}
	}
	if(tag == u"clipPath"_s && name == u"clipPathUnits"_s)
	{
		if(v != u"userSpaceOnUse" && v != u"objectBoundingBox")
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	if(name == u"transform"_s
	   && (tag == u"svg"_s || tag == u"g"_s || tag == u"rect"_s || tag == u"circle"_s
	       || tag == u"ellipse"_s || tag == u"line"_s || tag == u"polyline"_s
	       || tag == u"polygon"_s || tag == u"path"_s || tag == u"text"_s
	       || tag == u"tspan"_s || tag == u"clipPath"_s))
	{
		if(!isSafeExportTransform(v))
		{
			return false;
		}
		setAttr(outAttrs, name, v.toString());
		return true;
	}
	return false;
}

void writeExportNode(const QList<ExportNode>& nodes, qsizetype idx, QXmlStreamWriter& writer)
{
	const ExportNode& node = nodes.at(idx);
	if(node.isText)
	{
		writer.writeCharacters(node.text);
		return;
	}
	if(idx == 0)
	{
		writer.writeDefaultNamespace(SvgNamespaceUri);
		writer.writeStartElement(SvgNamespaceUri, u"svg"_s);
	}
	else
	{
		writer.writeStartElement(SvgNamespaceUri, node.tag);
	}
	for(const SvgAttr& attr : node.attrs)
	{
		writer.writeAttribute(attr.name, attr.value);
	}
	for(const qsizetype childIdx : node.children)
	{
		writeExportNode(nodes, childIdx, writer);
	}
	writer.writeEndElement();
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

	// 5. Resolve currentColor attributes/styles against theme.fg for embedded icons and labels.
	const QString withResolvedCurrentColor = resolveCurrentColor(withRxAttrs, theme.fg);

	// 6. Expand <text> elements containing <tspan> children into standalone <text> elements.
	const QString withExpandedTspans = expandTspansInSvg(withResolvedCurrentColor, fontFamily);

	// 7. Strip root font shorthand, ensure explicit font attributes, and prepend solid theme backdrop.
	return finalizeRootSvg(withExpandedTspans, fontFamily, theme.bg).toUtf8();
}

std::optional<QByteArray> safeMermaidExport(const QByteArray& processed)
{
	if(processed.isEmpty() || processed.size() > MaxMermaidExportBytes || processed.contains('\0'))
	{
		return std::nullopt;
	}
	QStringDecoder decoder(QStringDecoder::Utf8);
	const QString text = decoder.decode(processed);
	if(decoder.hasError() || text.isEmpty() || hasForbiddenExportCodeUnits(text) || containsForbiddenExportMarkup(text))
	{
		return std::nullopt;
	}

	QXmlStreamReader xml(text);
	xml.setNamespaceProcessing(true);
	xml.setEntityExpansionLimit(1);
	QList<ExportNode> nodes;
	QList<qsizetype> stack;
	QHash<QString, QString> definedIds;
	QList<ExportIdRef> refs;
	qsizetype elementCount = 0;
	bool seenRoot = false;

	while(!xml.atEnd())
	{
		const QXmlStreamReader::TokenType token = xml.readNext();
		switch(token)
		{
		case QXmlStreamReader::StartDocument:
		case QXmlStreamReader::EndDocument:
		case QXmlStreamReader::Comment:
			break;
		case QXmlStreamReader::DTD:
		case QXmlStreamReader::EntityReference:
		case QXmlStreamReader::ProcessingInstruction:
		case QXmlStreamReader::Invalid:
			return std::nullopt;
		case QXmlStreamReader::StartElement:
		{
			if(xml.isCDATA() || ++elementCount > MaxMermaidExportElements
			   || stack.size() >= MaxMermaidExportDepth)
			{
				return std::nullopt;
			}
			const QStringView nsUri = xml.namespaceUri();
			if(!nsUri.isEmpty() && nsUri != SvgNamespaceUri)
			{
				return std::nullopt;
			}
			for(const QXmlStreamNamespaceDeclaration& decl : xml.namespaceDeclarations())
			{
				const QStringView uri = decl.namespaceUri();
				if(!decl.prefix().isEmpty() || (uri != SvgNamespaceUri && !uri.isEmpty()))
				{
					return std::nullopt;
				}
			}
			const QString tag = xml.name().toString();
			if(!isAllowedExportElement(tag))
			{
				return std::nullopt;
			}
			if(stack.isEmpty())
			{
				if(seenRoot || tag != u"svg"_s)
				{
					return std::nullopt;
				}
				seenRoot = true;
			}

			ExportNode node;
			node.tag = tag;
			const QXmlStreamAttributes xmlAttrs = xml.attributes();
			if(xmlAttrs.size() > MaxMermaidExportAttrs)
			{
				return std::nullopt;
			}
			QSet<QString> seenAttrNames;
			QString deferredStyle;
			bool hasStyle = false;

			for(const QXmlStreamAttribute& attr : xmlAttrs)
			{
				const QStringView attrNs = attr.namespaceUri();
				const QString attrName = attr.name().toString();
				const QString lowerName = attrName.toLower();
				if(!attrNs.isEmpty())
				{
					if(attrNs == XmlNamespaceUri && attrName == u"space"_s)
					{
						const QStringView sp = attr.value().trimmed();
						if(sp != u"preserve" && sp != u"default")
						{
							return std::nullopt;
						}
						if(seenAttrNames.contains(u"xml:space"_s))
						{
							return std::nullopt;
						}
						seenAttrNames.insert(u"xml:space"_s);
						setAttr(node.attrs, u"xml:space"_s, sp.toString());
						continue;
					}
					return std::nullopt;
				}
				if(!attr.prefix().isEmpty() || attrName.contains(u':'))
				{
					return std::nullopt;
				}
				if(lowerName.startsWith(u"on"_s) || lowerName == u"href"_s || lowerName == u"data-href"_s
				   || lowerName == u"src"_s || lowerName == u"action"_s || lowerName == u"formaction"_s)
				{
					return std::nullopt;
				}
				if(seenAttrNames.contains(attrName))
				{
					return std::nullopt;
				}
				seenAttrNames.insert(attrName);

				const QStringView attrVal = attr.value();
				if(attrName == u"id"_s)
				{
					const QStringView idView = attrVal.trimmed();
					if(!isValidExportId(idView))
					{
						return std::nullopt;
					}
					const QString idStr = idView.toString();
					if(definedIds.contains(idStr))
					{
						return std::nullopt;
					}
					definedIds.insert(idStr, tag);
					setAttr(node.attrs, u"id"_s, idStr);
					continue;
				}
				if(attrName == u"class"_s || attrName == u"role"_s
				   || attrName == u"data-id"_s || attrName == u"data-icon"_s
				   || attrName == u"aria-roledescription"_s || attrName == u"aria-labelledby"_s
				   || attrName == u"aria-describedby"_s || attrName == u"aria-hidden"_s)
				{
					if(!isSafeExportMetadataValue(attrVal))
					{
						return std::nullopt;
					}
					continue;
				}
				if(attrName == u"style"_s)
				{
					deferredStyle = attrVal.toString();
					hasStyle = true;
					continue;
				}
				if(validateExportGeometryAttr(tag, attrName, attrVal, node.attrs))
				{
					continue;
				}
				if(validateExportPresentationAttr(attrName, attrVal, node.attrs, refs))
				{
					continue;
				}
				return std::nullopt;
			}

			if(hasStyle && !parseExportInlineStyle(deferredStyle, tag, node.attrs, refs))
			{
				return std::nullopt;
			}

			const qsizetype nodeIdx = nodes.size();
			if(!stack.isEmpty())
			{
				nodes[stack.back()].children.push_back(nodeIdx);
			}
			nodes.push_back(std::move(node));
			stack.push_back(nodeIdx);
			break;
		}
		case QXmlStreamReader::EndElement:
			if(stack.isEmpty())
			{
				return std::nullopt;
			}
			stack.pop_back();
			break;
		case QXmlStreamReader::Characters:
		{
			if(xml.isCDATA())
			{
				return std::nullopt;
			}
			if(stack.isEmpty())
			{
				if(!xml.isWhitespace())
				{
					return std::nullopt;
				}
				break;
			}
			const QString chars = xml.text().toString();
			const QString& parentTag = nodes.at(stack.back()).tag;
			if(parentTag == u"text"_s || parentTag == u"tspan"_s
			   || parentTag == u"title"_s || parentTag == u"desc"_s)
			{
				ExportNode textNode;
				textNode.isText = true;
				textNode.text = chars;
				const qsizetype textIdx = nodes.size();
				nodes[stack.back()].children.push_back(textIdx);
				nodes.push_back(std::move(textNode));
			}
			else if(!xml.isWhitespace())
			{
				return std::nullopt;
			}
			break;
		}
		case QXmlStreamReader::NoToken:
			break;
		}
	}

	if(xml.hasError() || !seenRoot || !stack.isEmpty() || nodes.isEmpty())
	{
		return std::nullopt;
	}

	for(const ExportIdRef& ref : std::as_const(refs))
	{
		const auto it = definedIds.constFind(ref.id);
		if(it == definedIds.cend())
		{
			return std::nullopt;
		}
		const QString& targetTag = it.value();
		if(ref.kind == ExportRefKind::Marker && targetTag != u"marker"_s)
		{
			return std::nullopt;
		}
		if(ref.kind == ExportRefKind::ClipPath && targetTag != u"clipPath"_s)
		{
			return std::nullopt;
		}
		if(ref.kind == ExportRefKind::PaintServer
		   && targetTag != u"linearGradient"_s && targetTag != u"radialGradient"_s)
		{
			return std::nullopt;
		}
	}

	QByteArray out;
	QXmlStreamWriter writer(&out);
	writer.setAutoFormatting(false);
	writeExportNode(nodes, 0, writer);
	if(writer.hasError() || out.isEmpty() || out.size() > MaxMermaidExportBytes)
	{
		return std::nullopt;
	}

	QSvgRenderer probe;
	if(!loadStaticSvgRenderer(probe, out, DiagramKind::Mermaid))
	{
		return std::nullopt;
	}
	const QSizeF size = resolveSvgLogicalSize(probe, {});
	if(!size.isValid() || size.isEmpty())
	{
		return std::nullopt;
	}
	return out;
}

bool loadStaticSvgRenderer(QSvgRenderer& renderer, const QByteArray& bytes, DiagramKind kind)
{
	renderer.setOptions(QtSvg::DisableAnimations);
	renderer.setAnimationEnabled(false);
	if(!renderer.load(bytes) || !renderer.isValid())
	{
		return false;
	}
	if(kind == DiagramKind::StaticSvg)
	{
		renderer.setAspectRatioMode(Qt::KeepAspectRatio);
	}
	return true;
}

QImage rasterizeMermaidSvg(const QByteArray& svg,
                           const QSizeF& logicalSize,
                           qreal dpr,
                           const QSize& requestedSize,
                           QString* errorOut,
                           DiagramKind kind)
{
	const QString staticSvgError = u"SVG preview unavailable"_s;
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
		setError(kind == DiagramKind::StaticSvg ? staticSvgError : u"Empty Mermaid SVG"_s);
		return {};
	}
	QSvgRenderer renderer;
	if(!loadStaticSvgRenderer(renderer, svg, kind))
	{
		if(kind == DiagramKind::StaticSvg)
		{
			setError(staticSvgError);
			return {};
		}
		QXmlStreamReader xml(svg);
		while(!xml.atEnd())
		{
			xml.readNext();
		}
		if(xml.hasError())
		{
			setError(u"Invalid Mermaid SVG XML at line %1, column %2: %3"_s
				.arg(xml.lineNumber())
				.arg(xml.columnNumber())
				.arg(xml.errorString()));
		}
		else
		{
			setError(u"QSvgRenderer rejected Mermaid SVG"_s);
		}
		return {};
	}

	const QSizeF baseSize = resolveSvgLogicalSize(renderer, logicalSize);
	if(!baseSize.isValid() || baseSize.isEmpty())
	{
		setError(kind == DiagramKind::StaticSvg ? staticSvgError : u"Mermaid SVG has empty logical size"_s);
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
		setError(kind == DiagramKind::StaticSvg ? staticSvgError : u"Failed to allocate Mermaid raster image"_s);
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

bool MermaidSvgDocument::load(const QByteArray& svg, const QSizeF& logicalSize, DiagramKind kind)
{
	if(svg.isEmpty())
	{
		clear();
		return false;
	}
	auto renderer = std::make_unique<QSvgRenderer>();
	if(!loadStaticSvgRenderer(*renderer, svg, kind))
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

void MermaidRenderer::renderAsync(const QString& source,
                                  const MermaidTheme& theme,
                                  std::function<void(MermaidRenderResult)> onDone,
                                  DiagramKind kind)
{
	if(kind == DiagramKind::Mermaid && !isAvailable())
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
			onDone({false, {}, {}, kind == DiagramKind::StaticSvg ? u"SVG preview unavailable"_s : u"Empty diagram"_s});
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
			m_queue.push_back(Task{source, theme, std::move(onDone), kind});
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

		MermaidRenderResult result;
		if(task.kind == DiagramKind::StaticSvg)
		{
			result = prepareSvgPreview(task.source);
		}
		else
		{
			if(!state.initialized)
			{
				initializeEngine(state);
				std::lock_guard lock(m_mutex);
				m_engineActive = state.engine != nullptr;
			}
			result = executeRender(state, task.source, task.theme);
		}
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

#include "mermaid_renderer.moc"
