#include "mermaid/svg_preview.h"

#include <QByteArray>
#include <QFont>
#include <QFontDatabase>
#include <QGuiApplication>
#include <QHash>
#include <QList>
#include <QSet>
#include <QSizeF>
#include <QString>
#include <QStringList>
#include <QStringView>
#include <QSvgRenderer>
#include <QXmlStreamReader>
#include <QXmlStreamWriter>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::mermaid
{

namespace
{

constexpr qsizetype MaxElements = 2048;
constexpr int MaxDepth = 32;
constexpr qsizetype MaxAttributesPerElement = 64;
constexpr qsizetype MaxCssBytes = 16 * 1024;
constexpr qsizetype MaxCssRules = 128;
constexpr qsizetype MaxStylePropApplications = 65536;
constexpr qsizetype MaxPathBytes = 64 * 1024;
constexpr qsizetype MaxNumberTokens = 16384;
constexpr qsizetype MaxIdLength = 64;
constexpr int MaxTransformOps = 16;
constexpr int MaxDashArrayItems = 64;
constexpr double MaxCoordinateAbs = 1e6;
constexpr double MaxStrokeWidth = 1000.0;
constexpr double MaxMiterLimit = 100.0;
constexpr double MaxDashAbs = 1e5;
constexpr double MinFontSizePx = 1.0;
constexpr double MaxFontSizePx = 512.0;
constexpr double MaxLetterSpacingAbs = 200.0;
constexpr double MaxLocalTransformScale = 1000.0;
constexpr double MaxCumulativeTransformScale = 10000.0;
constexpr double MinLogicalDim = 1.0;
constexpr double MaxLogicalDim = 4096.0;
constexpr double MaxLogicalArea = 8'388'608.0;
constexpr double MaxAspectRatio = 64.0;
constexpr double Pi = 3.14159265358979323846;

const QString SvgNamespace = u"http://www.w3.org/2000/svg"_s;
const QString XlinkNamespace = u"http://www.w3.org/1999/xlink"_s;
const QString SvgUnavailableError = u"SVG preview unavailable"_s;

MermaidRenderResult failResult()
{
	return {false, {}, {}, SvgUnavailableError};
}

bool hasForbiddenCodeUnits(QStringView text)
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

qsizetype utf8ByteCount(QStringView text)
{
	qsizetype bytes = 0;
	const qsizetype len = text.size();
	for(qsizetype i = 0; i < len; ++i)
	{
		const char16_t u = text.at(i).unicode();
		if(u < 0x80)
		{
			bytes += 1;
		}
		else if(u < 0x800)
		{
			bytes += 2;
		}
		else if(QChar::isHighSurrogate(u) && i + 1 < len && QChar::isLowSurrogate(text.at(i + 1).unicode()))
		{
			bytes += 4;
			++i;
		}
		else
		{
			bytes += 3;
		}
	}
	return bytes;
}

QStringView stripBomAndTrim(QStringView text)
{
	if(!text.isEmpty() && text.at(0) == QChar(0xFEFF))
	{
		text = text.sliced(1);
	}
	return text.trimmed();
}

bool containsForbiddenMarkup(QStringView text)
{
	return text.contains(u"<!DOCTYPE"_s, Qt::CaseInsensitive)
		|| text.contains(u"<!ENTITY"_s, Qt::CaseInsensitive)
		|| text.contains(u"<?xml-stylesheet"_s, Qt::CaseInsensitive);
}

QString formatNumber(double value)
{
	if(!std::isfinite(value) || std::abs(value) < 1e-12)
	{
		return u"0"_s;
	}
	return QString::number(value, 'g', 10);
}

bool isAsciiLetter(QChar ch)
{
	const char16_t u = ch.unicode();
	return (u >= u'a' && u <= u'z') || (u >= u'A' && u <= u'Z');
}

bool isAsciiDigit(QChar ch)
{
	const char16_t u = ch.unicode();
	return u >= u'0' && u <= u'9';
}

bool isHexDigit(QChar ch)
{
	const char16_t u = ch.unicode();
	return (u >= u'0' && u <= u'9') || (u >= u'a' && u <= u'f') || (u >= u'A' && u <= u'F');
}

int hexValue(QChar ch)
{
	const char16_t u = ch.unicode();
	if(u >= u'0' && u <= u'9')
	{
		return static_cast<int>(u - u'0');
	}
	if(u >= u'a' && u <= u'f')
	{
		return 10 + static_cast<int>(u - u'a');
	}
	if(u >= u'A' && u <= u'F')
	{
		return 10 + static_cast<int>(u - u'A');
	}
	return -1;
}

bool isValidId(QStringView id)
{
	if(id.isEmpty() || id.size() > MaxIdLength)
	{
		return false;
	}
	const QChar first = id.at(0);
	if(!isAsciiLetter(first) && first != u'_')
	{
		return false;
	}
	for(qsizetype i = 1; i < id.size(); ++i)
	{
		const QChar ch = id.at(i);
		if(!isAsciiLetter(ch) && !isAsciiDigit(ch) && ch != u'_' && ch != u'-' && ch != u'.')
		{
			return false;
		}
	}
	return true;
}

bool isValidClassToken(QStringView token)
{
	if(token.isEmpty() || token.size() > MaxIdLength)
	{
		return false;
	}
	const QChar first = token.at(0);
	if(!isAsciiLetter(first) && first != u'_' && first != u'-')
	{
		return false;
	}
	for(qsizetype i = 1; i < token.size(); ++i)
	{
		const QChar ch = token.at(i);
		if(!isAsciiLetter(ch) && !isAsciiDigit(ch) && ch != u'_' && ch != u'-')
		{
			return false;
		}
	}
	return true;
}

// Strict ASCII floating-point parser consuming the entire trimmed view.
std::optional<double> parseStrictNumber(QStringView raw, double maxAbs = MaxCoordinateAbs)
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
	bool hasIntDigits = false;
	while(i < s.size() && isAsciiDigit(s.at(i)))
	{
		hasIntDigits = true;
		++i;
	}
	bool hasFracDigits = false;
	if(i < s.size() && s.at(i) == u'.')
	{
		++i;
		while(i < s.size() && isAsciiDigit(s.at(i)))
		{
			hasFracDigits = true;
			++i;
		}
	}
	if(!hasIntDigits && !hasFracDigits)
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
		bool hasExpDigits = false;
		while(i < s.size() && isAsciiDigit(s.at(i)))
		{
			hasExpDigits = true;
			++i;
		}
		if(!hasExpDigits)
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

std::optional<double> parseOpacityValue(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty())
	{
		return std::nullopt;
	}
	if(s.endsWith(u'%'))
	{
		const auto pct = parseStrictNumber(s.chopped(1), 100.0);
		if(!pct.has_value() || *pct < 0.0 || *pct > 100.0)
		{
			return std::nullopt;
		}
		return *pct / 100.0;
	}
	const auto val = parseStrictNumber(s, 1.0);
	if(!val.has_value() || *val < 0.0 || *val > 1.0)
	{
		return std::nullopt;
	}
	return *val;
}

struct ParsedLength
{
	double value = 0.0;
	QString unit;
};

std::optional<ParsedLength> parseLength(QStringView raw, bool allowPercent, bool allowEm, bool allowNegative)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty())
	{
		return std::nullopt;
	}
	QString unit;
	QStringView numPart = s;
	if(s.endsWith(u"px"_s, Qt::CaseInsensitive))
	{
		numPart = s.chopped(2);
	}
	else if(allowPercent && s.endsWith(u'%'))
	{
		numPart = s.chopped(1);
		unit = u"%"_s;
	}
	else if(allowEm && s.endsWith(u"em"_s, Qt::CaseInsensitive))
	{
		numPart = s.chopped(2);
		unit = u"em"_s;
	}
	const auto val = parseStrictNumber(numPart);
	if(!val.has_value())
	{
		return std::nullopt;
	}
	if(!allowNegative && *val < 0.0)
	{
		return std::nullopt;
	}
	return ParsedLength{*val, unit};
}

QString formatLength(const ParsedLength& len)
{
	return formatNumber(len.value) + len.unit;
}

struct NamedColor
{
	QLatin1StringView name;
	uint32_t rgb;
};

// Standard CSS/SVG named colors (lowercase, sorted by name for binary search).
constexpr std::array<NamedColor, 148> NamedColors = {{
	{"aliceblue"_L1, 0xf0f8ff},      {"antiquewhite"_L1, 0xfaebd7}, {"aqua"_L1, 0x00ffff},
	{"aquamarine"_L1, 0x7fffd4},     {"azure"_L1, 0xf0ffff},        {"beige"_L1, 0xf5f5dc},
	{"bisque"_L1, 0xffe4c4},         {"black"_L1, 0x000000},        {"blanchedalmond"_L1, 0xffebcd},
	{"blue"_L1, 0x0000ff},           {"blueviolet"_L1, 0x8a2be2},   {"brown"_L1, 0xa52a2a},
	{"burlywood"_L1, 0xdeb887},      {"cadetblue"_L1, 0x5f9ea0},    {"chartreuse"_L1, 0x7fff00},
	{"chocolate"_L1, 0xd2691e},      {"coral"_L1, 0xff7f50},        {"cornflowerblue"_L1, 0x6495ed},
	{"cornsilk"_L1, 0xfff8dc},       {"crimson"_L1, 0xdc143c},      {"cyan"_L1, 0x00ffff},
	{"darkblue"_L1, 0x00008b},       {"darkcyan"_L1, 0x008b8b},     {"darkgoldenrod"_L1, 0xb8860b},
	{"darkgray"_L1, 0xa9a9a9},       {"darkgreen"_L1, 0x006400},    {"darkgrey"_L1, 0xa9a9a9},
	{"darkkhaki"_L1, 0xbdb76b},      {"darkmagenta"_L1, 0x8b008b},  {"darkolivegreen"_L1, 0x556b2f},
	{"darkorange"_L1, 0xff8c00},     {"darkorchid"_L1, 0x9932cc},   {"darkred"_L1, 0x8b0000},
	{"darksalmon"_L1, 0xe9967a},     {"darkseagreen"_L1, 0x8fbc8f}, {"darkslateblue"_L1, 0x483d8b},
	{"darkslategray"_L1, 0x2f4f4f},  {"darkslategrey"_L1, 0x2f4f4f},{"darkturquoise"_L1, 0x00ced1},
	{"darkviolet"_L1, 0x9400d3},     {"deeppink"_L1, 0xff1493},     {"deepskyblue"_L1, 0x00bfff},
	{"dimgray"_L1, 0x696969},        {"dimgrey"_L1, 0x696969},      {"dodgerblue"_L1, 0x1e90ff},
	{"firebrick"_L1, 0xb22222},      {"floralwhite"_L1, 0xfffaf0},  {"forestgreen"_L1, 0x228b22},
	{"fuchsia"_L1, 0xff00ff},        {"gainsboro"_L1, 0xdcdcdc},    {"ghostwhite"_L1, 0xf8f8ff},
	{"gold"_L1, 0xffd700},           {"goldenrod"_L1, 0xdaa520},    {"gray"_L1, 0x808080},
	{"green"_L1, 0x008000},          {"greenyellow"_L1, 0xadff2f},  {"grey"_L1, 0x808080},
	{"honeydew"_L1, 0xf0fff0},       {"hotpink"_L1, 0xff69b4},      {"indianred"_L1, 0xcd5c5c},
	{"indigo"_L1, 0x4b0082},         {"ivory"_L1, 0xfffff0},        {"khaki"_L1, 0xf0e68c},
	{"lavender"_L1, 0xe6e6fa},       {"lavenderblush"_L1, 0xfff0f5},{"lawngreen"_L1, 0x7cfc00},
	{"lemonchiffon"_L1, 0xfffacd},   {"lightblue"_L1, 0xadd8e6},    {"lightcoral"_L1, 0xf08080},
	{"lightcyan"_L1, 0xe0ffff},      {"lightgoldenrodyellow"_L1, 0xfafad2}, {"lightgray"_L1, 0xd3d3d3},
	{"lightgreen"_L1, 0x90ee90},     {"lightgrey"_L1, 0xd3d3d3},    {"lightpink"_L1, 0xffb6c1},
	{"lightsalmon"_L1, 0xffa07a},    {"lightseagreen"_L1, 0x20b2aa},{"lightskyblue"_L1, 0x87cefa},
	{"lightslategray"_L1, 0x778899}, {"lightslategrey"_L1, 0x778899},{"lightsteelblue"_L1, 0xb0c4de},
	{"lightyellow"_L1, 0xffffe0},    {"lime"_L1, 0x00ff00},         {"limegreen"_L1, 0x32cd32},
	{"linen"_L1, 0xfaf0e6},          {"magenta"_L1, 0xff00ff},      {"maroon"_L1, 0x800000},
	{"mediumaquamarine"_L1, 0x66cdaa},{"mediumblue"_L1, 0x0000cd},  {"mediumorchid"_L1, 0xba55d3},
	{"mediumpurple"_L1, 0x9370db},   {"mediumseagreen"_L1, 0x3cb371},{"mediumslateblue"_L1, 0x7b68ee},
	{"mediumspringgreen"_L1, 0x00fa9a},{"mediumturquoise"_L1, 0x48d1cc},{"mediumvioletred"_L1, 0xc71585},
	{"midnightblue"_L1, 0x191970},   {"mintcream"_L1, 0xf5fffa},    {"mistyrose"_L1, 0xffe4e1},
	{"moccasin"_L1, 0xffe4b5},       {"navajowhite"_L1, 0xffdead},  {"navy"_L1, 0x000080},
	{"oldlace"_L1, 0xfdf5e6},        {"olive"_L1, 0x808000},        {"olivedrab"_L1, 0x6b8e23},
	{"orange"_L1, 0xffa500},         {"orangered"_L1, 0xff4500},    {"orchid"_L1, 0xda70d6},
	{"palegoldenrod"_L1, 0xeee8aa},  {"palegreen"_L1, 0x98fb98},    {"paleturquoise"_L1, 0xafeeee},
	{"palevioletred"_L1, 0xdb7093},  {"papayawhip"_L1, 0xffefd5},   {"peachpuff"_L1, 0xffdab9},
	{"peru"_L1, 0xcd853f},           {"pink"_L1, 0xffc0cb},         {"plum"_L1, 0xdda0dd},
	{"powderblue"_L1, 0xb0e0e6},     {"purple"_L1, 0x800080},       {"rebeccapurple"_L1, 0x663399},
	{"red"_L1, 0xff0000},            {"rosybrown"_L1, 0xbc8f8f},    {"royalblue"_L1, 0x4169e1},
	{"saddlebrown"_L1, 0x8b4513},    {"salmon"_L1, 0xfa8072},       {"sandybrown"_L1, 0xf4a460},
	{"seagreen"_L1, 0x2e8b57},       {"seashell"_L1, 0xfff5ee},     {"sienna"_L1, 0xa0522d},
	{"silver"_L1, 0xc0c0c0},         {"skyblue"_L1, 0x87ceeb},      {"slateblue"_L1, 0x6a5acd},
	{"slategray"_L1, 0x708090},      {"slategrey"_L1, 0x708090},    {"snow"_L1, 0xfffafa},
	{"springgreen"_L1, 0x00ff7f},    {"steelblue"_L1, 0x4682b4},    {"tan"_L1, 0xd2b48c},
	{"teal"_L1, 0x008080},           {"thistle"_L1, 0xd8bfd8},      {"tomato"_L1, 0xff6347},
	{"turquoise"_L1, 0x40e0d0},      {"violet"_L1, 0xee82ee},       {"wheat"_L1, 0xf5deb3},
	{"white"_L1, 0xffffff},          {"whitesmoke"_L1, 0xf5f5f5},   {"yellow"_L1, 0xffff00},
	{"yellowgreen"_L1, 0x9acd32},
}};

QString formatHexRgb(int r, int g, int b)
{
	const int cr = std::clamp(r, 0, 255);
	const int cg = std::clamp(g, 0, 255);
	const int cb = std::clamp(b, 0, 255);
	return u"#%1%2%3"_s
		.arg(cr, 2, 16, u'0')
		.arg(cg, 2, 16, u'0')
		.arg(cb, 2, 16, u'0');
}

struct ParsedPaint
{
	bool isNone = false;
	bool isGradientRef = false;
	QString value; // "#rrggbb", "none", or "url(#id)"
	QString gradientId;
	double alpha = 1.0;
};

std::optional<int> parseRgbChannel(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty())
	{
		return std::nullopt;
	}
	if(s.endsWith(u'%'))
	{
		const auto pct = parseStrictNumber(s.chopped(1), 100.0);
		if(!pct.has_value() || *pct < 0.0 || *pct > 100.0)
		{
			return std::nullopt;
		}
		return static_cast<int>(std::lround((*pct / 100.0) * 255.0));
	}
	const auto val = parseStrictNumber(s, 255.0);
	if(!val.has_value() || *val < 0.0 || *val > 255.0)
	{
		return std::nullopt;
	}
	return static_cast<int>(std::lround(*val));
}

std::optional<ParsedPaint> parsePaint(QStringView raw, bool allowNone, bool allowGradientUrl)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 128)
	{
		return std::nullopt;
	}
	if(s.compare(u"none"_s, Qt::CaseInsensitive) == 0)
	{
		if(!allowNone)
		{
			return std::nullopt;
		}
		return ParsedPaint{.isNone = true, .isGradientRef = false, .value = u"none"_s, .gradientId = {}, .alpha = 1.0};
	}
	if(s.compare(u"transparent"_s, Qt::CaseInsensitive) == 0)
	{
		return ParsedPaint{.isNone = false, .isGradientRef = false, .value = u"#000000"_s, .gradientId = {}, .alpha = 0.0};
	}
	if(s.startsWith(u'#'))
	{
		const QStringView hex = s.sliced(1);
		for(qsizetype i = 0; i < hex.size(); ++i)
		{
			if(!isHexDigit(hex.at(i)))
			{
				return std::nullopt;
			}
		}
		if(hex.size() == 3)
		{
			const int r = hexValue(hex.at(0)) * 17;
			const int g = hexValue(hex.at(1)) * 17;
			const int b = hexValue(hex.at(2)) * 17;
			return ParsedPaint{.isNone = false, .isGradientRef = false, .value = formatHexRgb(r, g, b), .gradientId = {}, .alpha = 1.0};
		}
		if(hex.size() == 4)
		{
			const int r = hexValue(hex.at(0)) * 17;
			const int g = hexValue(hex.at(1)) * 17;
			const int b = hexValue(hex.at(2)) * 17;
			const double a = static_cast<double>(hexValue(hex.at(3)) * 17) / 255.0;
			return ParsedPaint{.isNone = false, .isGradientRef = false, .value = formatHexRgb(r, g, b), .gradientId = {}, .alpha = a};
		}
		if(hex.size() == 6)
		{
			const int r = hexValue(hex.at(0)) * 16 + hexValue(hex.at(1));
			const int g = hexValue(hex.at(2)) * 16 + hexValue(hex.at(3));
			const int b = hexValue(hex.at(4)) * 16 + hexValue(hex.at(5));
			return ParsedPaint{.isNone = false, .isGradientRef = false, .value = formatHexRgb(r, g, b), .gradientId = {}, .alpha = 1.0};
		}
		if(hex.size() == 8)
		{
			const int r = hexValue(hex.at(0)) * 16 + hexValue(hex.at(1));
			const int g = hexValue(hex.at(2)) * 16 + hexValue(hex.at(3));
			const int b = hexValue(hex.at(4)) * 16 + hexValue(hex.at(5));
			const double a = static_cast<double>(hexValue(hex.at(6)) * 16 + hexValue(hex.at(7))) / 255.0;
			return ParsedPaint{.isNone = false, .isGradientRef = false, .value = formatHexRgb(r, g, b), .gradientId = {}, .alpha = a};
		}
		return std::nullopt;
	}
	if(s.startsWith(u"rgb("_s, Qt::CaseInsensitive) && s.endsWith(u')'))
	{
		const QStringView inner = s.sliced(4, s.size() - 5);
		const QList<QStringView> parts = inner.split(u',');
		if(parts.size() != 3)
		{
			return std::nullopt;
		}
		const auto r = parseRgbChannel(parts.at(0));
		const auto g = parseRgbChannel(parts.at(1));
		const auto b = parseRgbChannel(parts.at(2));
		if(!r.has_value() || !g.has_value() || !b.has_value())
		{
			return std::nullopt;
		}
		return ParsedPaint{.isNone = false, .isGradientRef = false, .value = formatHexRgb(*r, *g, *b), .gradientId = {}, .alpha = 1.0};
	}
	if(s.startsWith(u"rgba("_s, Qt::CaseInsensitive) && s.endsWith(u')'))
	{
		const QStringView inner = s.sliced(5, s.size() - 6);
		const QList<QStringView> parts = inner.split(u',');
		if(parts.size() != 4)
		{
			return std::nullopt;
		}
		const auto r = parseRgbChannel(parts.at(0));
		const auto g = parseRgbChannel(parts.at(1));
		const auto b = parseRgbChannel(parts.at(2));
		const auto a = parseOpacityValue(parts.at(3));
		if(!r.has_value() || !g.has_value() || !b.has_value() || !a.has_value())
		{
			return std::nullopt;
		}
		return ParsedPaint{.isNone = false, .isGradientRef = false, .value = formatHexRgb(*r, *g, *b), .gradientId = {}, .alpha = *a};
	}
	if(allowGradientUrl && s.startsWith(u"url("_s, Qt::CaseInsensitive) && s.endsWith(u')'))
	{
		QStringView inner = s.sliced(4, s.size() - 5).trimmed();
		if(inner.size() >= 2 && ((inner.startsWith(u'\'') && inner.endsWith(u'\'')) || (inner.startsWith(u'"') && inner.endsWith(u'"'))))
		{
			inner = inner.sliced(1, inner.size() - 2);
		}
		if(!inner.startsWith(u'#'))
		{
			return std::nullopt;
		}
		const QStringView id = inner.sliced(1);
		if(!isValidId(id))
		{
			return std::nullopt;
		}
		const QString idStr = id.toString();
		return ParsedPaint{
			.isNone = false,
			.isGradientRef = true,
			.value = u"url(#%1)"_s.arg(idStr),
			.gradientId = idStr,
			.alpha = 1.0,
		};
	}

	const QString lower = s.toString().toLower();
	const auto it = std::lower_bound(
		NamedColors.cbegin(), NamedColors.cend(), lower,
		[](const NamedColor& entry, const QString& target) {
			return QString::compare(target, entry.name) > 0;
		});
	if(it != NamedColors.cend() && lower == it->name)
	{
		const int r = static_cast<int>((it->rgb >> 16) & 0xffu);
		const int g = static_cast<int>((it->rgb >> 8) & 0xffu);
		const int b = static_cast<int>(it->rgb & 0xffu);
		return ParsedPaint{.isNone = false, .isGradientRef = false, .value = formatHexRgb(r, g, b), .gradientId = {}, .alpha = 1.0};
	}
	return std::nullopt;
}

std::optional<QStringList> parseFontFamilyList(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 512)
	{
		return std::nullopt;
	}
	QStringList families;
	qsizetype i = 0;
	const qsizetype len = s.size();
	while(i < len)
	{
		while(i < len && s.at(i).isSpace())
		{
			++i;
		}
		if(i >= len)
		{
			return std::nullopt;
		}
		QString token;
		if(s.at(i) == u'\'' || s.at(i) == u'"')
		{
			const QChar quote = s.at(i);
			++i;
			const qsizetype start = i;
			while(i < len && s.at(i) != quote)
			{
				const QChar ch = s.at(i);
				if(ch.unicode() < 0x20 || ch == u'\\' || ch == u';' || ch == u'{' || ch == u'}' || ch == u'<' || ch == u'>')
				{
					return std::nullopt;
				}
				++i;
			}
			if(i >= len || s.at(i) != quote)
			{
				return std::nullopt;
			}
			token = s.sliced(start, i - start).trimmed().toString();
			++i;
			while(i < len && s.at(i).isSpace())
			{
				++i;
			}
		}
		else
		{
			const qsizetype start = i;
			while(i < len && s.at(i) != u',')
			{
				const QChar ch = s.at(i);
				if(!isAsciiLetter(ch) && !isAsciiDigit(ch) && ch != u' ' && ch != u'-' && ch != u'_')
				{
					return std::nullopt;
				}
				++i;
			}
			token = s.sliced(start, i - start).trimmed().toString();
		}
		if(token.isEmpty() || token.size() > 128 || token.contains(u"url("_s, Qt::CaseInsensitive))
		{
			return std::nullopt;
		}
		families.append(token);
		if(i < len)
		{
			if(s.at(i) != u',')
			{
				return std::nullopt;
			}
			++i;
			if(i >= len)
			{
				return std::nullopt; // trailing comma
			}
		}
	}
	if(families.isEmpty() || families.size() > 16)
	{
		return std::nullopt;
	}
	return families;
}

class FontResolver
{
public:
	QString resolve(const QStringList& candidates)
	{
		ensureLoaded();
		for(const QString& family : candidates)
		{
			const QString lower = family.toLower();
			if(const auto it = m_installed.constFind(lower); it != m_installed.constEnd())
			{
				return it.value();
			}
			if(lower == "monospace"_L1)
			{
				return m_fixedFont;
			}
			if(lower == "sans-serif"_L1 || lower == "system-ui"_L1 || lower == "ui-sans-serif"_L1)
			{
				return m_defaultFont;
			}
			if(lower == "serif"_L1)
			{
				return u"serif"_s;
			}
		}
		return m_defaultFont;
	}

private:
	void ensureLoaded()
	{
		if(m_loaded)
		{
			return;
		}
		m_loaded = true;
		const QStringList all = QFontDatabase::families();
		m_installed.reserve(all.size());
		for(const QString& family : all)
		{
			m_installed.insert(family.toLower(), family);
		}
		m_defaultFont = qGuiApp ? QGuiApplication::font().family() : u"sans-serif"_s;
		if(m_defaultFont.isEmpty())
		{
			m_defaultFont = u"sans-serif"_s;
		}
		m_fixedFont = QFontDatabase::systemFont(QFontDatabase::FixedFont).family();
		if(m_fixedFont.isEmpty())
		{
			m_fixedFont = u"monospace"_s;
		}
	}

	bool m_loaded = false;
	QHash<QString, QString> m_installed;
	QString m_defaultFont;
	QString m_fixedFont;
};

struct StyleValue
{
	QString normalized;
	std::optional<ParsedPaint> paint;
	std::optional<double> numericOpacity;
};

std::optional<QString> validateFontSize(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty())
	{
		return std::nullopt;
	}
	double px = 0.0;
	if(s.endsWith(u"px"_s, Qt::CaseInsensitive))
	{
		const auto v = parseStrictNumber(s.chopped(2), MaxFontSizePx);
		if(!v.has_value())
		{
			return std::nullopt;
		}
		px = *v;
	}
	else if(s.endsWith(u"pt"_s, Qt::CaseInsensitive))
	{
		const auto v = parseStrictNumber(s.chopped(2), MaxFontSizePx);
		if(!v.has_value())
		{
			return std::nullopt;
		}
		px = *v * (4.0 / 3.0);
	}
	else
	{
		const auto v = parseStrictNumber(s, MaxFontSizePx);
		if(!v.has_value())
		{
			return std::nullopt;
		}
		px = *v;
	}
	if(!std::isfinite(px) || px < MinFontSizePx || px > MaxFontSizePx)
	{
		return std::nullopt;
	}
	return formatNumber(px);
}

std::optional<QString> validateFontWeight(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.compare(u"normal"_s, Qt::CaseInsensitive) == 0)
	{
		return u"normal"_s;
	}
	if(s.compare(u"bold"_s, Qt::CaseInsensitive) == 0)
	{
		return u"bold"_s;
	}
	if(s.compare(u"bolder"_s, Qt::CaseInsensitive) == 0)
	{
		return u"bolder"_s;
	}
	if(s.compare(u"lighter"_s, Qt::CaseInsensitive) == 0)
	{
		return u"lighter"_s;
	}
	const auto v = parseStrictNumber(s, 1000.0);
	if(!v.has_value() || *v < 1.0 || *v > 1000.0 || std::floor(*v) != *v)
	{
		return std::nullopt;
	}
	return QString::number(static_cast<int>(*v));
}

std::optional<QString> validateFontStyle(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.compare(u"normal"_s, Qt::CaseInsensitive) == 0)
	{
		return u"normal"_s;
	}
	if(s.compare(u"italic"_s, Qt::CaseInsensitive) == 0)
	{
		return u"italic"_s;
	}
	if(s.compare(u"oblique"_s, Qt::CaseInsensitive) == 0)
	{
		return u"oblique"_s;
	}
	return std::nullopt;
}

std::optional<QString> validateDashArray(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.compare(u"none"_s, Qt::CaseInsensitive) == 0)
	{
		return u"none"_s;
	}
	if(s.isEmpty() || s.size() > 1024)
	{
		return std::nullopt;
	}
	QStringList out;
	qsizetype i = 0;
	const qsizetype len = s.size();
	while(i < len)
	{
		while(i < len && (s.at(i).isSpace() || s.at(i) == u','))
		{
			++i;
		}
		if(i >= len)
		{
			break;
		}
		const qsizetype start = i;
		while(i < len && !s.at(i).isSpace() && s.at(i) != u',')
		{
			++i;
		}
		QStringView token = s.sliced(start, i - start);
		if(token.endsWith(u"px"_s, Qt::CaseInsensitive))
		{
			token = token.chopped(2);
		}
		const auto val = parseStrictNumber(token, MaxDashAbs);
		if(!val.has_value() || *val < 0.0 || out.size() >= MaxDashArrayItems)
		{
			return std::nullopt;
		}
		out.append(formatNumber(*val));
	}
	if(out.isEmpty())
	{
		return std::nullopt;
	}
	return out.join(u' ');
}

bool isPresentationProperty(QStringView prop)
{
	return prop == u"fill" || prop == u"fill-opacity" || prop == u"fill-rule"
		|| prop == u"stroke" || prop == u"stroke-opacity" || prop == u"stroke-width"
		|| prop == u"stroke-linecap" || prop == u"stroke-linejoin" || prop == u"stroke-miterlimit"
		|| prop == u"stroke-dasharray" || prop == u"stroke-dashoffset"
		|| prop == u"opacity"
		|| prop == u"stop-color" || prop == u"stop-opacity"
		|| prop == u"font-family" || prop == u"font-size" || prop == u"font-weight" || prop == u"font-style"
		|| prop == u"text-anchor" || prop == u"dominant-baseline" || prop == u"letter-spacing"
		|| prop == u"display" || prop == u"visibility";
}

bool parseAndStorePresentationProp(
	QStringView prop,
	QStringView rawValue,
	FontResolver& fonts,
	QList<std::pair<QString, StyleValue>>& out)
{
	const QStringView v = rawValue.trimmed();
	if(v.isEmpty())
	{
		return false;
	}

	if(prop == u"font")
	{
		// Minimal safe shorthand: [italic|oblique|normal]? [bold|normal|100..900]? <size>px <family-list>
		qsizetype pos = 0;
		const qsizetype len = v.size();
		auto nextToken = [&]() -> std::optional<QStringView> {
			while(pos < len && v.at(pos).isSpace())
			{
				++pos;
			}
			if(pos >= len)
			{
				return std::nullopt;
			}
			const qsizetype start = pos;
			while(pos < len && !v.at(pos).isSpace())
			{
				++pos;
			}
			return v.sliced(start, pos - start);
		};
		std::optional<QString> stylePart;
		std::optional<QString> weightPart;
		std::optional<QString> sizePart;
		while(pos < len)
		{
			const auto tok = nextToken();
			if(!tok.has_value())
			{
				break;
			}
			if(tok->contains(u'/'))
			{
				return false; // reject line-height shorthand
			}
			if(!sizePart.has_value())
			{
				if(!stylePart.has_value())
				{
					if(const auto st = validateFontStyle(*tok); st.has_value())
					{
						stylePart = *st;
						continue;
					}
				}
				if(!weightPart.has_value())
				{
					if(const auto wt = validateFontWeight(*tok); wt.has_value())
					{
						weightPart = *wt;
						continue;
					}
				}
				if(tok->endsWith(u"px"_s, Qt::CaseInsensitive) || tok->endsWith(u"pt"_s, Qt::CaseInsensitive))
				{
					if(const auto sz = validateFontSize(*tok); sz.has_value())
					{
						sizePart = *sz;
						break;
					}
				}
				return false;
			}
		}
		if(!sizePart.has_value())
		{
			return false;
		}
		const QStringView familyRest = v.sliced(pos).trimmed();
		const auto famList = parseFontFamilyList(familyRest);
		if(!famList.has_value())
		{
			return false;
		}
		if(stylePart.has_value())
		{
			out.append({u"font-style"_s, StyleValue{*stylePart, std::nullopt, std::nullopt}});
		}
		if(weightPart.has_value())
		{
			out.append({u"font-weight"_s, StyleValue{*weightPart, std::nullopt, std::nullopt}});
		}
		out.append({u"font-size"_s, StyleValue{*sizePart, std::nullopt, std::nullopt}});
		out.append({u"font-family"_s, StyleValue{fonts.resolve(*famList), std::nullopt, std::nullopt}});
		return true;
	}

	if(!isPresentationProperty(prop))
	{
		return false;
	}

	if(prop == u"fill" || prop == u"stroke")
	{
		const auto paint = parsePaint(v, true, true);
		if(!paint.has_value())
		{
			return false;
		}
		out.append({prop.toString(), StyleValue{paint->value, paint, std::nullopt}});
		return true;
	}
	if(prop == u"stop-color")
	{
		const auto paint = parsePaint(v, false, false);
		if(!paint.has_value())
		{
			return false;
		}
		out.append({u"stop-color"_s, StyleValue{paint->value, paint, std::nullopt}});
		return true;
	}
	if(prop == u"opacity" || prop == u"fill-opacity" || prop == u"stroke-opacity" || prop == u"stop-opacity")
	{
		const auto op = parseOpacityValue(v);
		if(!op.has_value())
		{
			return false;
		}
		out.append({prop.toString(), StyleValue{formatNumber(*op), std::nullopt, *op}});
		return true;
	}
	if(prop == u"fill-rule")
	{
		if(v == u"nonzero" || v == u"evenodd")
		{
			out.append({u"fill-rule"_s, StyleValue{v.toString(), std::nullopt, std::nullopt}});
			return true;
		}
		return false;
	}
	if(prop == u"stroke-width")
	{
		const auto len = parseLength(v, false, false, false);
		if(!len.has_value() || len->value > MaxStrokeWidth)
		{
			return false;
		}
		out.append({u"stroke-width"_s, StyleValue{formatNumber(len->value), std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"stroke-linecap")
	{
		if(v == u"butt" || v == u"round" || v == u"square")
		{
			out.append({u"stroke-linecap"_s, StyleValue{v.toString(), std::nullopt, std::nullopt}});
			return true;
		}
		return false;
	}
	if(prop == u"stroke-linejoin")
	{
		if(v == u"miter" || v == u"round" || v == u"bevel")
		{
			out.append({u"stroke-linejoin"_s, StyleValue{v.toString(), std::nullopt, std::nullopt}});
			return true;
		}
		return false;
	}
	if(prop == u"stroke-miterlimit")
	{
		const auto ml = parseStrictNumber(v, MaxMiterLimit);
		if(!ml.has_value() || *ml < 1.0)
		{
			return false;
		}
		out.append({u"stroke-miterlimit"_s, StyleValue{formatNumber(*ml), std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"stroke-dasharray")
	{
		const auto da = validateDashArray(v);
		if(!da.has_value())
		{
			return false;
		}
		out.append({u"stroke-dasharray"_s, StyleValue{*da, std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"stroke-dashoffset")
	{
		const auto len = parseLength(v, false, false, true);
		if(!len.has_value() || std::abs(len->value) > MaxDashAbs)
		{
			return false;
		}
		out.append({u"stroke-dashoffset"_s, StyleValue{formatNumber(len->value), std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"font-family")
	{
		const auto famList = parseFontFamilyList(v);
		if(!famList.has_value())
		{
			return false;
		}
		out.append({u"font-family"_s, StyleValue{fonts.resolve(*famList), std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"font-size")
	{
		const auto sz = validateFontSize(v);
		if(!sz.has_value())
		{
			return false;
		}
		out.append({u"font-size"_s, StyleValue{*sz, std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"font-weight")
	{
		const auto wt = validateFontWeight(v);
		if(!wt.has_value())
		{
			return false;
		}
		out.append({u"font-weight"_s, StyleValue{*wt, std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"font-style")
	{
		const auto st = validateFontStyle(v);
		if(!st.has_value())
		{
			return false;
		}
		out.append({u"font-style"_s, StyleValue{*st, std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"text-anchor")
	{
		if(v == u"start" || v == u"middle" || v == u"end")
		{
			out.append({u"text-anchor"_s, StyleValue{v.toString(), std::nullopt, std::nullopt}});
			return true;
		}
		return false;
	}
	if(prop == u"dominant-baseline")
	{
		if(v == u"auto" || v == u"middle" || v == u"central" || v == u"hanging"
		   || v == u"alphabetic" || v == u"text-before-edge" || v == u"text-after-edge"
		   || v == u"ideographic" || v == u"mathematical")
		{
			out.append({u"dominant-baseline"_s, StyleValue{v.toString(), std::nullopt, std::nullopt}});
			return true;
		}
		return false;
	}
	if(prop == u"letter-spacing")
	{
		if(v == u"normal")
		{
			out.append({u"letter-spacing"_s, StyleValue{u"normal"_s, std::nullopt, std::nullopt}});
			return true;
		}
		const auto len = parseLength(v, false, true, true);
		if(!len.has_value() || std::abs(len->value) > MaxLetterSpacingAbs)
		{
			return false;
		}
		out.append({u"letter-spacing"_s, StyleValue{formatLength(*len), std::nullopt, std::nullopt}});
		return true;
	}
	if(prop == u"display")
	{
		if(v == u"inline" || v == u"block" || v == u"none")
		{
			out.append({u"display"_s, StyleValue{v.toString(), std::nullopt, std::nullopt}});
			return true;
		}
		return false;
	}
	if(prop == u"visibility")
	{
		if(v == u"visible" || v == u"hidden")
		{
			out.append({u"visibility"_s, StyleValue{v.toString(), std::nullopt, std::nullopt}});
			return true;
		}
		return false;
	}
	return false;
}

bool containsForbiddenCssTokens(QStringView css)
{
	return css.contains(u"/*"_s)
		|| css.contains(u"*/"_s)
		|| css.contains(u'\\')
		|| css.contains(u'@')
		|| css.contains(u"!important"_s, Qt::CaseInsensitive)
		|| css.contains(u"var("_s, Qt::CaseInsensitive)
		|| css.contains(u"expression("_s, Qt::CaseInsensitive);
}

bool parseCssDeclarations(
	QStringView declBlock,
	FontResolver& fonts,
	QList<std::pair<QString, StyleValue>>& out)
{
	if(containsForbiddenCssTokens(declBlock))
	{
		return false;
	}
	QHash<QString, qsizetype> indexByProp;
	indexByProp.reserve(out.size());
	for(qsizetype i = 0; i < out.size(); ++i)
	{
		indexByProp.insert(out.at(i).first, i);
	}
	QList<std::pair<QString, StyleValue>> single;
	single.reserve(4);

	const qsizetype len = declBlock.size();
	qsizetype pos = 0;
	while(pos < len)
	{
		const qsizetype start = pos;
		QChar quote{};
		while(pos < len)
		{
			const QChar ch = declBlock.at(pos);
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
		const QStringView decl = declBlock.sliced(start, pos - start).trimmed();
		if(pos < len && declBlock.at(pos) == u';')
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
		single.clear();
		if(!parseAndStorePresentationProp(prop, val, fonts, single))
		{
			return false;
		}
		for(auto& [k, v] : single)
		{
			if(const auto it = indexByProp.constFind(k); it != indexByProp.constEnd())
			{
				out[it.value()].second = std::move(v);
			}
			else
			{
				const qsizetype idx = out.size();
				indexByProp.insert(k, idx);
				out.append({std::move(k), std::move(v)});
			}
		}
	}
	return true;
}

struct StyleRule
{
	QString tag;       // empty for .class
	QString className; // empty for tag
	int specificity = 0; // 1 = tag, 2 = .class, 3 = tag.class
	qsizetype order = 0;
	QList<std::pair<QString, StyleValue>> declarations;
};

bool isAllowedElementName(QStringView name)
{
	return name == u"svg" || name == u"g" || name == u"defs" || name == u"title" || name == u"desc"
		|| name == u"style" || name == u"rect" || name == u"circle" || name == u"ellipse"
		|| name == u"line" || name == u"polyline" || name == u"polygon" || name == u"path"
		|| name == u"text" || name == u"tspan"
		|| name == u"linearGradient" || name == u"radialGradient" || name == u"stop";
}

bool parseStyleSheet(
	QStringView css,
	FontResolver& fonts,
	qsizetype& cssBytesUsed,
	qsizetype& ruleCount,
	QList<StyleRule>& rules)
{
	cssBytesUsed += utf8ByteCount(css);
	if(cssBytesUsed > MaxCssBytes)
	{
		return false;
	}
	if(containsForbiddenCssTokens(css))
	{
		return false;
	}

	qsizetype pos = 0;
	const qsizetype len = css.size();
	while(pos < len)
	{
		while(pos < len && css.at(pos).isSpace())
		{
			++pos;
		}
		if(pos >= len)
		{
			break;
		}
		const qsizetype openBrace = css.indexOf(u'{', pos);
		if(openBrace <= pos)
		{
			return false;
		}
		const QStringView selectorList = css.sliced(pos, openBrace - pos).trimmed();
		if(selectorList.isEmpty() || selectorList.contains(u'}'))
		{
			return false;
		}
		qsizetype bodyPos = openBrace + 1;
		QChar quote{};
		while(bodyPos < len)
		{
			const QChar ch = css.at(bodyPos);
			if(quote.isNull())
			{
				if(ch == u'\'' || ch == u'"')
				{
					quote = ch;
				}
				else if(ch == u'{')
				{
					return false; // nested rules forbidden
				}
				else if(ch == u'}')
				{
					break;
				}
			}
			else if(ch == quote)
			{
				quote = QChar{};
			}
			++bodyPos;
		}
		if(bodyPos >= len || css.at(bodyPos) != u'}' || !quote.isNull())
		{
			return false;
		}
		const QStringView body = css.sliced(openBrace + 1, bodyPos - (openBrace + 1));
		pos = bodyPos + 1;

		QList<std::pair<QString, StyleValue>> decls;
		if(!parseCssDeclarations(body, fonts, decls))
		{
			return false;
		}

		const QList<QStringView> selectors = selectorList.split(u',');
		if(selectors.isEmpty())
		{
			return false;
		}
		QSet<QString> seenSelectors;
		for(const QStringView rawSel : selectors)
		{
			const QStringView sel = rawSel.trimmed();
			if(sel.isEmpty())
			{
				return false;
			}
			if(sel.contains(u':') || sel.contains(u'[') || sel.contains(u'#') || sel.contains(u'*')
			   || sel.contains(u'>') || sel.contains(u'+') || sel.contains(u'~'))
			{
				return false;
			}
			for(qsizetype k = 0; k < sel.size(); ++k)
			{
				if(sel.at(k).isSpace())
				{
					return false; // descendant combinator forbidden
				}
			}

			StyleRule rule;
			const qsizetype dot = sel.indexOf(u'.');
			if(dot < 0)
			{
				if(!isAllowedElementName(sel))
				{
					return false;
				}
				rule.tag = sel.toString();
				rule.specificity = 1;
			}
			else if(dot == 0)
			{
				const QStringView cls = sel.sliced(1);
				if(!isValidClassToken(cls))
				{
					return false;
				}
				rule.className = cls.toString();
				rule.specificity = 2;
			}
			else
			{
				const QStringView tagPart = sel.sliced(0, dot);
				const QStringView clsPart = sel.sliced(dot + 1);
				if(!isAllowedElementName(tagPart) || !isValidClassToken(clsPart))
				{
					return false;
				}
				rule.tag = tagPart.toString();
				rule.className = clsPart.toString();
				rule.specificity = 3;
			}

			const QString selKey = sel.toString();
			if(seenSelectors.contains(selKey))
			{
				continue;
			}
			seenSelectors.insert(selKey);
			if(++ruleCount > MaxCssRules)
			{
				return false;
			}
			if(decls.isEmpty())
			{
				continue;
			}
			rule.order = ruleCount;
			rule.declarations = decls;
			rules.append(std::move(rule));
		}
	}
	return true;
}

struct Matrix2x2
{
	// Linear part of SVG affine matrix(a, b, c, d, e, f):
	// [ a  c ]
	// [ b  d ]
	double a = 1.0;
	double b = 0.0;
	double c = 0.0;
	double d = 1.0;
};

Matrix2x2 multiplyMatrix(const Matrix2x2& lhs, const Matrix2x2& rhs)
{
	return {
		lhs.a * rhs.a + lhs.c * rhs.b,
		lhs.b * rhs.a + lhs.d * rhs.b,
		lhs.a * rhs.c + lhs.c * rhs.d,
		lhs.b * rhs.c + lhs.d * rhs.d,
	};
}

bool isFiniteMatrix(const Matrix2x2& m)
{
	return std::isfinite(m.a) && std::isfinite(m.b) && std::isfinite(m.c) && std::isfinite(m.d);
}

double matrixMaxSingularValue(const Matrix2x2& m)
{
	const double s1 = std::hypot(m.a + m.d, m.b - m.c);
	const double s2 = std::hypot(m.a - m.d, m.b + m.c);
	return 0.5 * (s1 + s2);
}

struct ValidatedTransform
{
	QString normalized;
	Matrix2x2 matrix{};
};

std::optional<ValidatedTransform> validateTransform(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 2048)
	{
		return std::nullopt;
	}
	qsizetype pos = 0;
	const qsizetype len = s.size();
	int opCount = 0;
	Matrix2x2 composed{};
	QStringList normalizedOps;

	while(pos < len)
	{
		while(pos < len && (s.at(pos).isSpace() || s.at(pos) == u','))
		{
			++pos;
		}
		if(pos >= len)
		{
			break;
		}
		if(++opCount > MaxTransformOps)
		{
			return std::nullopt;
		}
		const qsizetype nameStart = pos;
		while(pos < len && isAsciiLetter(s.at(pos)))
		{
			++pos;
		}
		const QStringView funcName = s.sliced(nameStart, pos - nameStart);
		while(pos < len && s.at(pos).isSpace())
		{
			++pos;
		}
		if(pos >= len || s.at(pos) != u'(')
		{
			return std::nullopt;
		}
		++pos;
		const qsizetype argStart = pos;
		const qsizetype closeParen = s.indexOf(u')', pos);
		if(closeParen < 0)
		{
			return std::nullopt;
		}
		const QStringView argStr = s.sliced(argStart, closeParen - argStart);
		pos = closeParen + 1;

		QList<double> args;
		QStringList formattedArgs;
		qsizetype ap = 0;
		while(ap < argStr.size())
		{
			while(ap < argStr.size() && (argStr.at(ap).isSpace() || argStr.at(ap) == u','))
			{
				++ap;
			}
			if(ap >= argStr.size())
			{
				break;
			}
			const qsizetype tokStart = ap;
			while(ap < argStr.size() && !argStr.at(ap).isSpace() && argStr.at(ap) != u',')
			{
				++ap;
			}
			const auto num = parseStrictNumber(argStr.sliced(tokStart, ap - tokStart));
			if(!num.has_value())
			{
				return std::nullopt;
			}
			const QString formatted = formatNumber(*num);
			const auto emitted = parseStrictNumber(formatted);
			if(!emitted.has_value())
			{
				return std::nullopt;
			}
			formattedArgs.append(formatted);
			args.append(*emitted);
		}

		Matrix2x2 opMatrix{};
		if(funcName == u"translate")
		{
			if(args.size() != 1 && args.size() != 2)
			{
				return std::nullopt;
			}
		}
		else if(funcName == u"scale")
		{
			if(args.size() != 1 && args.size() != 2)
			{
				return std::nullopt;
			}
			const double sx = args.at(0);
			const double sy = args.size() == 2 ? args.at(1) : sx;
			opMatrix = {sx, 0.0, 0.0, sy};
		}
		else if(funcName == u"rotate")
		{
			if(args.size() != 1 && args.size() != 3)
			{
				return std::nullopt;
			}
			const double rad = args.at(0) * Pi / 180.0;
			const double cs = std::cos(rad);
			const double sn = std::sin(rad);
			opMatrix = {cs, sn, -sn, cs};
		}
		else if(funcName == u"skewX")
		{
			if(args.size() != 1 || std::abs(args.at(0)) >= 89.0)
			{
				return std::nullopt;
			}
			const double t = std::tan(args.at(0) * Pi / 180.0);
			opMatrix = {1.0, 0.0, t, 1.0};
		}
		else if(funcName == u"skewY")
		{
			if(args.size() != 1 || std::abs(args.at(0)) >= 89.0)
			{
				return std::nullopt;
			}
			const double t = std::tan(args.at(0) * Pi / 180.0);
			opMatrix = {1.0, t, 0.0, 1.0};
		}
		else if(funcName == u"matrix")
		{
			if(args.size() != 6)
			{
				return std::nullopt;
			}
			opMatrix = {args.at(0), args.at(1), args.at(2), args.at(3)};
		}
		else
		{
			return std::nullopt;
		}
		if(!isFiniteMatrix(opMatrix))
		{
			return std::nullopt;
		}
		const double opScale = matrixMaxSingularValue(opMatrix);
		if(!std::isfinite(opScale) || opScale > MaxLocalTransformScale)
		{
			return std::nullopt;
		}
		composed = multiplyMatrix(composed, opMatrix);
		if(!isFiniteMatrix(composed))
		{
			return std::nullopt;
		}
		const double composedScale = matrixMaxSingularValue(composed);
		if(!std::isfinite(composedScale) || composedScale > MaxLocalTransformScale)
		{
			return std::nullopt;
		}
		normalizedOps.append(u"%1(%2)"_s.arg(funcName.toString(), formattedArgs.join(u' ')));
	}
	if(opCount == 0)
	{
		return std::nullopt;
	}
	return ValidatedTransform{normalizedOps.join(u' '), composed};
}

bool validatePointsAttr(QStringView raw, qsizetype& pathBytesUsed, qsizetype& numberTokensUsed)
{
	pathBytesUsed += utf8ByteCount(raw);
	if(pathBytesUsed > MaxPathBytes)
	{
		return false;
	}
	qsizetype pos = 0;
	const qsizetype len = raw.size();
	qsizetype count = 0;
	while(pos < len)
	{
		while(pos < len && (raw.at(pos).isSpace() || raw.at(pos) == u','))
		{
			++pos;
		}
		if(pos >= len)
		{
			break;
		}
		const qsizetype start = pos;
		while(pos < len && !raw.at(pos).isSpace() && raw.at(pos) != u',')
		{
			++pos;
		}
		if(!parseStrictNumber(raw.sliced(start, pos - start)).has_value())
		{
			return false;
		}
		++count;
		if(++numberTokensUsed > MaxNumberTokens)
		{
			return false;
		}
	}
	return count >= 2 && (count % 2 == 0);
}

bool consumePathNumber(QStringView d, qsizetype& pos, qsizetype& numberTokensUsed)
{
	const qsizetype len = d.size();
	while(pos < len && (d.at(pos).isSpace() || d.at(pos) == u','))
	{
		++pos;
	}
	if(pos >= len)
	{
		return false;
	}
	const qsizetype start = pos;
	if(d.at(pos) == u'+' || d.at(pos) == u'-')
	{
		++pos;
	}
	bool hasInt = false;
	while(pos < len && isAsciiDigit(d.at(pos)))
	{
		hasInt = true;
		++pos;
	}
	bool hasFrac = false;
	if(pos < len && d.at(pos) == u'.')
	{
		++pos;
		while(pos < len && isAsciiDigit(d.at(pos)))
		{
			hasFrac = true;
			++pos;
		}
	}
	if(!hasInt && !hasFrac)
	{
		return false;
	}
	if(pos < len && (d.at(pos) == u'e' || d.at(pos) == u'E'))
	{
		++pos;
		if(pos < len && (d.at(pos) == u'+' || d.at(pos) == u'-'))
		{
			++pos;
		}
		bool hasExp = false;
		while(pos < len && isAsciiDigit(d.at(pos)))
		{
			hasExp = true;
			++pos;
		}
		if(!hasExp)
		{
			return false;
		}
	}
	if(!parseStrictNumber(d.sliced(start, pos - start)).has_value())
	{
		return false;
	}
	return ++numberTokensUsed <= MaxNumberTokens;
}

bool consumeArcFlag(QStringView d, qsizetype& pos, qsizetype& numberTokensUsed)
{
	const qsizetype len = d.size();
	while(pos < len && (d.at(pos).isSpace() || d.at(pos) == u','))
	{
		++pos;
	}
	if(pos >= len || (d.at(pos) != u'0' && d.at(pos) != u'1'))
	{
		return false;
	}
	++pos;
	return ++numberTokensUsed <= MaxNumberTokens;
}

bool validatePathData(QStringView raw, qsizetype& pathBytesUsed, qsizetype& numberTokensUsed)
{
	pathBytesUsed += utf8ByteCount(raw);
	if(pathBytesUsed > MaxPathBytes)
	{
		return false;
	}
	const QStringView d = raw.trimmed();
	if(d.isEmpty())
	{
		return false;
	}
	qsizetype pos = 0;
	const qsizetype len = d.size();
	QChar cmd{};
	bool sawMove = false;

	auto skipSep = [&]() {
		while(pos < len && (d.at(pos).isSpace() || d.at(pos) == u','))
		{
			++pos;
		}
	};

	while(pos < len)
	{
		skipSep();
		if(pos >= len)
		{
			break;
		}
		const QChar ch = d.at(pos);
		if(isAsciiLetter(ch))
		{
			cmd = ch;
			++pos;
			if(cmd == u'M' || cmd == u'm')
			{
				sawMove = true;
			}
			else if(!sawMove)
			{
				return false;
			}
			if(cmd == u'Z' || cmd == u'z')
			{
				continue;
			}
		}
		else
		{
			if(cmd.isNull() || cmd == u'Z' || cmd == u'z')
			{
				return false;
			}
			if(cmd == u'M')
			{
				cmd = u'L';
			}
			else if(cmd == u'm')
			{
				cmd = u'l';
			}
		}

		const QChar upper = cmd.toUpper();
		int paramCount = 0;
		if(upper == u'H' || upper == u'V')
		{
			paramCount = 1;
		}
		else if(upper == u'M' || upper == u'L' || upper == u'T')
		{
			paramCount = 2;
		}
		else if(upper == u'S' || upper == u'Q')
		{
			paramCount = 4;
		}
		else if(upper == u'C')
		{
			paramCount = 6;
		}
		else if(upper == u'A')
		{
			if(!consumePathNumber(d, pos, numberTokensUsed)
			   || !consumePathNumber(d, pos, numberTokensUsed)
			   || !consumePathNumber(d, pos, numberTokensUsed)
			   || !consumeArcFlag(d, pos, numberTokensUsed)
			   || !consumeArcFlag(d, pos, numberTokensUsed)
			   || !consumePathNumber(d, pos, numberTokensUsed)
			   || !consumePathNumber(d, pos, numberTokensUsed))
			{
				return false;
			}
			continue;
		}
		else
		{
			return false;
		}

		for(int k = 0; k < paramCount; ++k)
		{
			if(!consumePathNumber(d, pos, numberTokensUsed))
			{
				return false;
			}
		}
	}
	return sawMove;
}

struct RootDimensions
{
	QSizeF logicalSize;
	double vbMinX = 0.0;
	double vbMinY = 0.0;
	double vbWidth = 0.0;
	double vbHeight = 0.0;
	Matrix2x2 rootTransform{};
};

struct RootDimAttr
{
	bool present = false;
	bool isFullPercent = false;
	double px = 0.0;
};

std::optional<RootDimAttr> parseRootDimension(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty())
	{
		return std::nullopt;
	}
	if(s == u"100%")
	{
		return RootDimAttr{.present = true, .isFullPercent = true, .px = 0.0};
	}
	QStringView numPart = s;
	if(s.endsWith(u"px"_s, Qt::CaseInsensitive))
	{
		numPart = s.chopped(2);
	}
	const auto val = parseStrictNumber(numPart);
	if(!val.has_value() || *val <= 0.0)
	{
		return std::nullopt;
	}
	return RootDimAttr{.present = true, .isFullPercent = false, .px = *val};
}

std::optional<std::array<double, 4>> parseViewBox(QStringView raw)
{
	const QStringView s = raw.trimmed();
	if(s.isEmpty() || s.size() > 256)
	{
		return std::nullopt;
	}
	std::array<double, 4> vals{};
	int count = 0;
	qsizetype pos = 0;
	const qsizetype len = s.size();
	while(pos < len)
	{
		while(pos < len && s.at(pos).isSpace())
		{
			++pos;
		}
		if(count > 0 && pos < len && s.at(pos) == u',')
		{
			++pos;
			while(pos < len && s.at(pos).isSpace())
			{
				++pos;
			}
			if(pos >= len)
			{
				return std::nullopt;
			}
		}
		if(pos >= len)
		{
			break;
		}
		if(count >= 4)
		{
			return std::nullopt;
		}
		const qsizetype start = pos;
		while(pos < len && !s.at(pos).isSpace() && s.at(pos) != u',')
		{
			++pos;
		}
		const auto v = parseStrictNumber(s.sliced(start, pos - start));
		if(!v.has_value())
		{
			return std::nullopt;
		}
		vals[static_cast<size_t>(count)] = *v;
		++count;
	}
	if(count != 4 || vals[2] <= 0.0 || vals[3] <= 0.0)
	{
		return std::nullopt;
	}
	const auto formattedW = parseStrictNumber(formatNumber(vals[2]));
	const auto formattedH = parseStrictNumber(formatNumber(vals[3]));
	if(!formattedW.has_value() || !formattedH.has_value() || *formattedW <= 0.0 || *formattedH <= 0.0)
	{
		return std::nullopt;
	}
	return vals;
}

std::optional<RootDimensions> resolveSize(const QXmlStreamAttributes& rootAttrs)
{
	std::optional<std::array<double, 4>> vb;
	RootDimAttr wAttr;
	RootDimAttr hAttr;

	for(const QXmlStreamAttribute& attr : rootAttrs)
	{
		const QStringView name = attr.name();
		if(name == u"viewBox")
		{
			vb = parseViewBox(attr.value());
			if(!vb.has_value())
			{
				return std::nullopt;
			}
		}
		else if(name == u"width")
		{
			const auto parsed = parseRootDimension(attr.value());
			if(!parsed.has_value())
			{
				return std::nullopt;
			}
			wAttr = *parsed;
		}
		else if(name == u"height")
		{
			const auto parsed = parseRootDimension(attr.value());
			if(!parsed.has_value())
			{
				return std::nullopt;
			}
			hAttr = *parsed;
		}
	}

	const bool hasW = wAttr.present && !wAttr.isFullPercent;
	const bool hasH = hAttr.present && !hAttr.isFullPercent;
	double finalW = 0.0;
	double finalH = 0.0;
	double vbMinX = 0.0;
	double vbMinY = 0.0;
	double vbW = 0.0;
	double vbH = 0.0;

	if(vb.has_value())
	{
		vbMinX = (*vb)[0];
		vbMinY = (*vb)[1];
		vbW = (*vb)[2];
		vbH = (*vb)[3];
		if(hasW && hasH)
		{
			finalW = wAttr.px;
			finalH = hAttr.px;
		}
		else if(hasW)
		{
			finalW = wAttr.px;
			finalH = finalW * (vbH / vbW);
		}
		else if(hasH)
		{
			finalH = hAttr.px;
			finalW = finalH * (vbW / vbH);
		}
		else
		{
			finalW = vbW;
			finalH = vbH;
		}
	}
	else
	{
		if(!hasW || !hasH)
		{
			return std::nullopt;
		}
		finalW = wAttr.px;
		finalH = hAttr.px;
		vbMinX = 0.0;
		vbMinY = 0.0;
		vbW = finalW;
		vbH = finalH;
	}

	if(!std::isfinite(finalW) || !std::isfinite(finalH)
	   || finalW < MinLogicalDim || finalW > MaxLogicalDim
	   || finalH < MinLogicalDim || finalH > MaxLogicalDim
	   || (finalW * finalH) > MaxLogicalArea)
	{
		return std::nullopt;
	}
	const double aspect = std::max(finalW / finalH, finalH / finalW);
	if(!std::isfinite(aspect) || aspect > MaxAspectRatio)
	{
		return std::nullopt;
	}
	const auto emittedW = parseStrictNumber(formatNumber(finalW));
	const auto emittedH = parseStrictNumber(formatNumber(finalH));
	const auto emittedVbW = parseStrictNumber(formatNumber(vbW));
	const auto emittedVbH = parseStrictNumber(formatNumber(vbH));
	if(!emittedW.has_value() || !emittedH.has_value()
	   || !emittedVbW.has_value() || !emittedVbH.has_value()
	   || *emittedW <= 0.0 || *emittedH <= 0.0
	   || *emittedVbW <= 0.0 || *emittedVbH <= 0.0)
	{
		return std::nullopt;
	}
	const double scaleX = *emittedW / *emittedVbW;
	const double scaleY = *emittedH / *emittedVbH;
	if(!std::isfinite(scaleX) || !std::isfinite(scaleY))
	{
		return std::nullopt;
	}
	const double rootScale = std::min(scaleX, scaleY);
	const Matrix2x2 rootTransform{
		rootScale,
		0.0,
		0.0,
		rootScale,
	};
	if(!isFiniteMatrix(rootTransform)
	   || matrixMaxSingularValue(rootTransform) > MaxCumulativeTransformScale)
	{
		return std::nullopt;
	}
	return RootDimensions{QSizeF(finalW, finalH), vbMinX, vbMinY, vbW, vbH, rootTransform};
}

struct SvgNode
{
	bool isText = false;
	qsizetype parent = -1;
	QString tag;
	QString text;
	QStringList classes;
	QList<std::pair<QString, QString>> geometryAttrs;
	QList<std::pair<QString, StyleValue>> presentationAttrs;
	QList<std::pair<QString, StyleValue>> inlineStyleAttrs;
	QList<std::pair<QString, QString>> resolvedAttrs;
	QList<qsizetype> children;
	Matrix2x2 cumulativeTransform{};
};

struct StaticSvg
{
	RootDimensions dims;
	QList<SvgNode> nodes;
	QList<StyleRule> rules;
	QSet<QString> gradientIds;
	QHash<QString, Matrix2x2> gradientTransforms;
	QSet<QString> allIds;
};

bool isGeometryAttrForTag(QStringView tag, QStringView attr)
{
	if(tag == u"rect")
	{
		return attr == u"x" || attr == u"y" || attr == u"width" || attr == u"height" || attr == u"rx" || attr == u"ry";
	}
	if(tag == u"circle")
	{
		return attr == u"cx" || attr == u"cy" || attr == u"r";
	}
	if(tag == u"ellipse")
	{
		return attr == u"cx" || attr == u"cy" || attr == u"rx" || attr == u"ry";
	}
	if(tag == u"line")
	{
		return attr == u"x1" || attr == u"y1" || attr == u"x2" || attr == u"y2";
	}
	if(tag == u"polyline" || tag == u"polygon")
	{
		return attr == u"points";
	}
	if(tag == u"path")
	{
		return attr == u"d";
	}
	if(tag == u"text")
	{
		return attr == u"x" || attr == u"y" || attr == u"dx" || attr == u"dy" || attr == u"textLength";
	}
	if(tag == u"tspan")
	{
		return attr == u"x" || attr == u"y" || attr == u"dx" || attr == u"dy";
	}
	if(tag == u"linearGradient")
	{
		return attr == u"x1" || attr == u"y1" || attr == u"x2" || attr == u"y2"
			|| attr == u"gradientUnits" || attr == u"spreadMethod" || attr == u"gradientTransform";
	}
	if(tag == u"radialGradient")
	{
		return attr == u"cx" || attr == u"cy" || attr == u"r" || attr == u"fx" || attr == u"fy"
			|| attr == u"gradientUnits" || attr == u"spreadMethod" || attr == u"gradientTransform";
	}
	if(tag == u"stop")
	{
		return attr == u"offset";
	}
	return false;
}

bool validateAndStoreGeometryAttr(
	QStringView tag,
	QStringView attr,
	QStringView value,
	qsizetype& pathBytesUsed,
	qsizetype& numberTokensUsed,
	Matrix2x2& outGradientTransform,
	QList<std::pair<QString, QString>>& out)
{
	if(attr == u"d")
	{
		if(!validatePathData(value, pathBytesUsed, numberTokensUsed))
		{
			return false;
		}
		out.append({u"d"_s, value.trimmed().toString()});
		return true;
	}
	if(attr == u"points")
	{
		if(!validatePointsAttr(value, pathBytesUsed, numberTokensUsed))
		{
			return false;
		}
		out.append({u"points"_s, value.trimmed().toString()});
		return true;
	}
	if(attr == u"gradientUnits")
	{
		const QStringView v = value.trimmed();
		if(v == u"objectBoundingBox" || v == u"userSpaceOnUse")
		{
			out.append({u"gradientUnits"_s, v.toString()});
			return true;
		}
		return false;
	}
	if(attr == u"spreadMethod")
	{
		const QStringView v = value.trimmed();
		if(v == u"pad" || v == u"reflect" || v == u"repeat")
		{
			out.append({u"spreadMethod"_s, v.toString()});
			return true;
		}
		return false;
	}
	if(attr == u"gradientTransform")
	{
		const auto validated = validateTransform(value);
		if(!validated.has_value())
		{
			return false;
		}
		if(!isFiniteMatrix(validated->matrix)
		   || matrixMaxSingularValue(validated->matrix) > MaxCumulativeTransformScale)
		{
			return false;
		}
		outGradientTransform = validated->matrix;
		out.append({u"gradientTransform"_s, validated->normalized});
		return true;
	}
	if(attr == u"offset")
	{
		const auto op = parseOpacityValue(value);
		if(!op.has_value())
		{
			return false;
		}
		out.append({u"offset"_s, formatNumber(*op)});
		return true;
	}

	const bool isGradient = (tag == u"linearGradient" || tag == u"radialGradient");
	const bool isTextDelta = ((tag == u"text" || tag == u"tspan") && (attr == u"dx" || attr == u"dy"));
	const bool nonNegative = (attr == u"width" || attr == u"height" || attr == u"r" || attr == u"rx" || attr == u"ry" || attr == u"textLength");
	const auto len = parseLength(value, isGradient, isTextDelta, !nonNegative);
	if(!len.has_value())
	{
		return false;
	}
	out.append({attr.toString(), formatLength(*len)});
	return true;
}

bool tagAllowsPresentation(QStringView tag)
{
	return tag == u"svg" || tag == u"g" || tag == u"rect" || tag == u"circle" || tag == u"ellipse"
		|| tag == u"line" || tag == u"polyline" || tag == u"polygon" || tag == u"path"
		|| tag == u"text" || tag == u"tspan" || tag == u"stop";
}

bool tagAllowsTransform(QStringView tag)
{
	return tag == u"g" || tag == u"rect" || tag == u"circle" || tag == u"ellipse"
		|| tag == u"line" || tag == u"polyline" || tag == u"polygon" || tag == u"path"
		|| tag == u"text" || tag == u"tspan";
}

bool isValidParentChild(QStringView parentTag, QStringView childTag)
{
	if(childTag == u"svg")
	{
		return false; // nested <svg> forbidden
	}
	if(parentTag == u"title" || parentTag == u"desc" || parentTag == u"style" || parentTag == u"stop")
	{
		return false;
	}
	if(parentTag == u"linearGradient" || parentTag == u"radialGradient")
	{
		return childTag == u"stop" || childTag == u"title" || childTag == u"desc";
	}
	if(childTag == u"stop")
	{
		return false;
	}
	if(childTag == u"tspan")
	{
		return parentTag == u"text" || parentTag == u"tspan";
	}
	if(parentTag == u"text" || parentTag == u"tspan")
	{
		return childTag == u"tspan" || childTag == u"title" || childTag == u"desc";
	}
	if(childTag == u"style")
	{
		return parentTag == u"svg" || parentTag == u"defs" || parentTag == u"g";
	}
	if(parentTag == u"defs")
	{
		return childTag == u"style" || childTag == u"linearGradient" || childTag == u"radialGradient"
			|| childTag == u"title" || childTag == u"desc";
	}
	return parentTag == u"svg" || parentTag == u"g";
}

std::optional<StaticSvg> readStaticSvg(QStringView source)
{
	if(source.isEmpty() || source.size() > MaxSvgSourceBytes || hasForbiddenCodeUnits(source))
	{
		return std::nullopt;
	}
	const QStringView trimmed = stripBomAndTrim(source);
	if(trimmed.isEmpty() || utf8ByteCount(trimmed) > MaxSvgSourceBytes || containsForbiddenMarkup(trimmed))
	{
		return std::nullopt;
	}

	const QString xmlSource = trimmed.toString();
	QXmlStreamReader reader(xmlSource);
	reader.setNamespaceProcessing(true);
	reader.setEntityExpansionLimit(0);
	StaticSvg doc;
	FontResolver fonts;
	QList<qsizetype> openStack;
	bool rootSeen = false;
	bool rootClosed = false;
	QString rootNamespace;
	qsizetype elementCount = 0;
	qsizetype cssBytesUsed = 0;
	qsizetype cssRuleCount = 0;
	qsizetype pathBytesUsed = 0;
	qsizetype numberTokensUsed = 0;
	bool inStyle = false;
	QString styleBuffer;

	while(!reader.atEnd())
	{
		const QXmlStreamReader::TokenType token = reader.readNext();
		if(reader.hasError())
		{
			return std::nullopt;
		}
		switch(token)
		{
		case QXmlStreamReader::StartDocument: {
			const QStringView enc = reader.documentEncoding();
			if(!enc.isEmpty() && enc.compare(u"UTF-8"_s, Qt::CaseInsensitive) != 0)
			{
				return std::nullopt;
			}
			break;
		}
		case QXmlStreamReader::EndDocument:
			break;
		case QXmlStreamReader::DTD:
		case QXmlStreamReader::EntityReference:
		case QXmlStreamReader::ProcessingInstruction:
		case QXmlStreamReader::Invalid:
			return std::nullopt;
		case QXmlStreamReader::Comment:
			break;
		case QXmlStreamReader::Characters: {
			if(openStack.isEmpty())
			{
				if(!reader.isWhitespace())
				{
					return std::nullopt;
				}
				break;
			}
			if(inStyle)
			{
				styleBuffer += reader.text();
				if(utf8ByteCount(styleBuffer) > MaxCssBytes)
				{
					return std::nullopt;
				}
				break;
			}
			const qsizetype parentIdx = openStack.last();
			const QString& parentTag = doc.nodes.at(parentIdx).tag;
			if(parentTag == u"text" || parentTag == u"tspan" || parentTag == u"title" || parentTag == u"desc")
			{
				const QString chunk = reader.text().toString();
				if(!chunk.isEmpty())
				{
					const qsizetype textIdx = doc.nodes.size();
					SvgNode textNode;
					textNode.isText = true;
					textNode.parent = parentIdx;
					textNode.text = chunk;
					doc.nodes.append(std::move(textNode));
					doc.nodes[parentIdx].children.append(textIdx);
				}
			}
			else if(!reader.isWhitespace())
			{
				return std::nullopt;
			}
			break;
		}
		case QXmlStreamReader::StartElement: {
			if(rootClosed)
			{
				return std::nullopt; // multiple roots
			}
			if(++elementCount > MaxElements)
			{
				return std::nullopt;
			}
			if(openStack.size() >= MaxDepth)
			{
				return std::nullopt;
			}
			if(!reader.prefix().isEmpty())
			{
				return std::nullopt;
			}
			const QString tag = reader.name().toString();
			const QString ns = reader.namespaceUri().toString();
			const QXmlStreamNamespaceDeclarations nsDecls = reader.namespaceDeclarations();

			if(!rootSeen)
			{
				if(tag != u"svg")
				{
					return std::nullopt;
				}
				if(!ns.isEmpty() && ns != SvgNamespace)
				{
					return std::nullopt;
				}
				for(const QXmlStreamNamespaceDeclaration& decl : nsDecls)
				{
					if(decl.prefix().isEmpty())
					{
						if(decl.namespaceUri() != SvgNamespace)
						{
							return std::nullopt;
						}
					}
					else if(decl.prefix() == u"xlink" && decl.namespaceUri() == XlinkNamespace)
					{
						// Accept unused standard xmlns:xlink declaration; never emitted.
					}
					else
					{
						return std::nullopt;
					}
				}
				rootSeen = true;
				rootNamespace = ns;
			}
			else
			{
				if(!nsDecls.isEmpty() || ns != rootNamespace)
				{
					return std::nullopt;
				}
				if(!isAllowedElementName(tag))
				{
					return std::nullopt;
				}
				const QString& parentTag = doc.nodes.at(openStack.last()).tag;
				if(!isValidParentChild(parentTag, tag))
				{
					return std::nullopt;
				}
			}

			const QXmlStreamAttributes attrs = reader.attributes();
			if(attrs.size() > MaxAttributesPerElement)
			{
				return std::nullopt;
			}
			if(tag == u"svg")
			{
				const auto dims = resolveSize(attrs);
				if(!dims.has_value())
				{
					return std::nullopt;
				}
				doc.dims = *dims;
			}

			SvgNode node;
			node.tag = tag;
			node.parent = openStack.isEmpty() ? -1 : openStack.last();
			const Matrix2x2 parentTransform = node.parent >= 0
				? doc.nodes.at(node.parent).cumulativeTransform
				: doc.dims.rootTransform;
			Matrix2x2 localTransform{};
			Matrix2x2 gradientLocalTransform{};
			QString gradientId;
			QSet<QString> seenAttrNames;

			for(const QXmlStreamAttribute& attr : attrs)
			{
				if(!attr.namespaceUri().isEmpty() || !attr.prefix().isEmpty())
				{
					return std::nullopt;
				}
				const QString attrName = attr.name().toString();
				const QString lowerName = attrName.toLower();
				if(lowerName.startsWith(u"on"_s) || lowerName == u"href"_s || attrName.contains(u':'))
				{
					return std::nullopt;
				}
				if(seenAttrNames.contains(attrName))
				{
					return std::nullopt;
				}
				seenAttrNames.insert(attrName);

				const QStringView attrVal = attr.value();
				if(tag == u"svg")
				{
					if(attrName == u"viewBox" || attrName == u"width" || attrName == u"height")
					{
						continue; // handled by resolveSize
					}
					if(attrName == u"preserveAspectRatio")
					{
						const QString trimmedPar = attrVal.trimmed().toString().simplified();
						if(trimmedPar != u"xMidYMid meet" && trimmedPar != u"xMidYMid")
						{
							return std::nullopt;
						}
						continue;
					}
					if(attrName == u"version")
					{
						const QStringView ver = attrVal.trimmed();
						if(ver != u"1.1" && ver != u"1.2" && ver != u"2.0")
						{
							return std::nullopt;
						}
						continue;
					}
					if(attrName == u"x" || attrName == u"y")
					{
						const auto v = parseLength(attrVal, false, false, true);
						if(!v.has_value() || v->value != 0.0)
						{
							return std::nullopt;
						}
						continue;
					}
				}

				if(tag == u"style")
				{
					if(attrName == u"type")
					{
						const QStringView t = attrVal.trimmed();
						if(!t.isEmpty() && t.compare(u"text/css"_s, Qt::CaseInsensitive) != 0)
						{
							return std::nullopt;
						}
						continue;
					}
					return std::nullopt;
				}

				if(attrName == u"id")
				{
					const QStringView idView = attrVal.trimmed();
					if(!isValidId(idView))
					{
						return std::nullopt;
					}
					const QString idStr = idView.toString();
					if(doc.allIds.contains(idStr))
					{
						return std::nullopt;
					}
					doc.allIds.insert(idStr);
					if(tag == u"linearGradient" || tag == u"radialGradient")
					{
						doc.gradientIds.insert(idStr);
						gradientId = idStr;
					}
					node.geometryAttrs.append({u"id"_s, idStr});
					continue;
				}

				if(attrName == u"class" && tagAllowsPresentation(tag))
				{
					QSet<QString> seenClasses;
					qsizetype clsPos = 0;
					const qsizetype clsLen = attrVal.size();
					while(clsPos < clsLen)
					{
						while(clsPos < clsLen && attrVal.at(clsPos).isSpace())
						{
							++clsPos;
						}
						if(clsPos >= clsLen)
						{
							break;
						}
						const qsizetype clsStart = clsPos;
						while(clsPos < clsLen && !attrVal.at(clsPos).isSpace())
						{
							++clsPos;
						}
						const QStringView cls = attrVal.sliced(clsStart, clsPos - clsStart);
						if(!isValidClassToken(cls))
						{
							return std::nullopt;
						}
						const QString clsStr = cls.toString();
						if(!seenClasses.contains(clsStr))
						{
							seenClasses.insert(clsStr);
							node.classes.append(clsStr);
						}
					}
					continue;
				}

				if(attrName == u"style" && tagAllowsPresentation(tag))
				{
					cssBytesUsed += utf8ByteCount(attrVal);
					if(cssBytesUsed > MaxCssBytes)
					{
						return std::nullopt;
					}
					if(!parseCssDeclarations(attrVal, fonts, node.inlineStyleAttrs))
					{
						return std::nullopt;
					}
					continue;
				}

				if(attrName == u"transform" && tagAllowsTransform(tag))
				{
					const auto validated = validateTransform(attrVal);
					if(!validated.has_value())
					{
						return std::nullopt;
					}
					const Matrix2x2 composed = multiplyMatrix(parentTransform, validated->matrix);
					if(!isFiniteMatrix(composed) || matrixMaxSingularValue(composed) > MaxCumulativeTransformScale)
					{
						return std::nullopt;
					}
					localTransform = validated->matrix;
					node.geometryAttrs.append({u"transform"_s, validated->normalized});
					continue;
				}

				if(isGeometryAttrForTag(tag, attrName))
				{
					if(!validateAndStoreGeometryAttr(tag, attrName, attrVal, pathBytesUsed, numberTokensUsed,
					                                 gradientLocalTransform, node.geometryAttrs))
					{
						return std::nullopt;
					}
					continue;
				}

				if(tagAllowsPresentation(tag) && isPresentationProperty(attrName))
				{
					if(!parseAndStorePresentationProp(attrName, attrVal, fonts, node.presentationAttrs))
					{
						return std::nullopt;
					}
					continue;
				}

				// Reject any unrecognized attribute.
				return std::nullopt;
			}

			if((tag == u"linearGradient" || tag == u"radialGradient") && !gradientId.isEmpty())
			{
				doc.gradientTransforms.insert(gradientId, gradientLocalTransform);
			}

			node.cumulativeTransform = multiplyMatrix(parentTransform, localTransform);
			if(!isFiniteMatrix(node.cumulativeTransform)
			   || matrixMaxSingularValue(node.cumulativeTransform) > MaxCumulativeTransformScale)
			{
				return std::nullopt;
			}

			const qsizetype nodeIdx = doc.nodes.size();
			if(node.parent >= 0)
			{
				doc.nodes[node.parent].children.append(nodeIdx);
			}
			doc.nodes.append(std::move(node));
			openStack.append(nodeIdx);
			if(tag == u"style")
			{
				inStyle = true;
				styleBuffer.clear();
			}
			break;
		}
		case QXmlStreamReader::EndElement: {
			if(openStack.isEmpty())
			{
				return std::nullopt;
			}
			const qsizetype closingIdx = openStack.takeLast();
			if(inStyle && doc.nodes.at(closingIdx).tag == u"style")
			{
				inStyle = false;
				if(!parseStyleSheet(styleBuffer, fonts, cssBytesUsed, cssRuleCount, doc.rules))
				{
					return std::nullopt;
				}
				styleBuffer.clear();
			}
			if(openStack.isEmpty())
			{
				rootClosed = true;
			}
			break;
		}
		case QXmlStreamReader::NoToken:
			break;
		}
	}

	if(reader.hasError() || !rootSeen || !rootClosed || doc.nodes.isEmpty())
	{
		return std::nullopt;
	}
	return doc;
}

struct InheritedPaintState
{
	double fillChannelOpacity = 1.0;
	double strokeChannelOpacity = 1.0;
	bool ancestorSyntheticFillAlpha = false;
	bool ancestorSyntheticStrokeAlpha = false;
	QString fillGradientId;
	QString strokeGradientId;
};

bool isGraphicsElement(QStringView tag)
{
	return tag == u"rect" || tag == u"circle" || tag == u"ellipse" || tag == u"line"
		|| tag == u"polyline" || tag == u"polygon" || tag == u"path"
		|| tag == u"text" || tag == u"tspan";
}

bool validateGradientReferenceTransform(
	const StaticSvg& doc,
	const Matrix2x2& nodeTransform,
	const QString& gradientId)
{
	const auto gradIt = doc.gradientTransforms.constFind(gradientId);
	if(gradIt == doc.gradientTransforms.constEnd())
	{
		return false;
	}
	const Matrix2x2 combined = multiplyMatrix(nodeTransform, gradIt.value());
	return isFiniteMatrix(combined)
		&& matrixMaxSingularValue(combined) <= MaxCumulativeTransformScale;
}

bool ruleMatchesNode(const StyleRule& rule, const SvgNode& node)
{
	if(!rule.tag.isEmpty() && rule.tag != node.tag)
	{
		return false;
	}
	if(!rule.className.isEmpty() && !node.classes.contains(rule.className))
	{
		return false;
	}
	return true;
}

bool applyStaticStylesNode(
	StaticSvg& doc,
	qsizetype nodeIdx,
	const InheritedPaintState& inherited,
	qsizetype& stylePropApplications)
{
	SvgNode& node = doc.nodes[nodeIdx];
	if(node.isText || node.tag == u"style")
	{
		return true;
	}

	QHash<QString, StyleValue> resolved;
	QStringList propOrder;
	auto assignProp = [&](const QString& key, const StyleValue& value) -> bool {
		if(++stylePropApplications > MaxStylePropApplications)
		{
			return false;
		}
		if(!resolved.contains(key))
		{
			propOrder.append(key);
		}
		resolved.insert(key, value);
		return true;
	};

	// Cascade order: presentation attrs (0) < tag (1) < .class (2) < tag.class (3) < inline style (4).
	for(const auto& [k, v] : std::as_const(node.presentationAttrs))
	{
		if(!assignProp(k, v))
		{
			return false;
		}
	}
	for(int spec = 1; spec <= 3; ++spec)
	{
		for(const StyleRule& rule : std::as_const(doc.rules))
		{
			if(rule.specificity == spec && ruleMatchesNode(rule, node))
			{
				for(const auto& [k, v] : std::as_const(rule.declarations))
				{
					if(!assignProp(k, v))
					{
						return false;
					}
				}
			}
		}
	}
	for(const auto& [k, v] : std::as_const(node.inlineStyleAttrs))
	{
		if(!assignProp(k, v))
		{
			return false;
		}
	}
	// Verify gradient url(#id) references exist and stay within composed transform scale bounds.
	for(const QString& paintKey : {u"fill"_s, u"stroke"_s})
	{
		if(const auto it = resolved.constFind(paintKey); it != resolved.constEnd() && it->paint.has_value() && it->paint->isGradientRef)
		{
			if(!doc.gradientIds.contains(it->paint->gradientId)
			   || !validateGradientReferenceTransform(doc, node.cumulativeTransform, it->paint->gradientId))
			{
				return false;
			}
		}
	}

	InheritedPaintState nextState = inherited;
	bool emitFillOpacityOverride = false;
	double finalFillOpacity = 1.0;
	bool emitStrokeOpacityOverride = false;
	double finalStrokeOpacity = 1.0;
	bool emitStopOpacityOverride = false;
	double finalStopOpacity = 1.0;

	const auto fillIt = resolved.constFind(u"fill"_s);
	const auto fillOpIt = resolved.constFind(u"fill-opacity"_s);
	if(fillOpIt != resolved.constEnd() && fillOpIt->numericOpacity.has_value())
	{
		nextState.fillChannelOpacity = *fillOpIt->numericOpacity;
	}
	if(fillIt != resolved.constEnd() && fillIt->paint.has_value())
	{
		nextState.fillGradientId = fillIt->paint->isGradientRef ? fillIt->paint->gradientId : QString{};
		const double paintAlpha = fillIt->paint->alpha;
		if(paintAlpha < 1.0)
		{
			finalFillOpacity = nextState.fillChannelOpacity * paintAlpha;
			emitFillOpacityOverride = true;
			nextState.ancestorSyntheticFillAlpha = true;
		}
		else if(inherited.ancestorSyntheticFillAlpha)
		{
			// Restore true channel opacity so an ancestor's synthetic rgba() alpha doesn't leak.
			finalFillOpacity = nextState.fillChannelOpacity;
			emitFillOpacityOverride = true;
			nextState.ancestorSyntheticFillAlpha = false;
		}
	}
	else if(fillOpIt != resolved.constEnd() && fillOpIt->numericOpacity.has_value() && inherited.ancestorSyntheticFillAlpha)
	{
		// Cannot safely preserve inherited rgba() paint alpha when a descendant only overrides fill-opacity.
		return false;
	}

	const auto strokeIt = resolved.constFind(u"stroke"_s);
	const auto strokeOpIt = resolved.constFind(u"stroke-opacity"_s);
	if(strokeOpIt != resolved.constEnd() && strokeOpIt->numericOpacity.has_value())
	{
		nextState.strokeChannelOpacity = *strokeOpIt->numericOpacity;
	}
	if(strokeIt != resolved.constEnd() && strokeIt->paint.has_value())
	{
		nextState.strokeGradientId = strokeIt->paint->isGradientRef ? strokeIt->paint->gradientId : QString{};
		const double paintAlpha = strokeIt->paint->alpha;
		if(paintAlpha < 1.0)
		{
			finalStrokeOpacity = nextState.strokeChannelOpacity * paintAlpha;
			emitStrokeOpacityOverride = true;
			nextState.ancestorSyntheticStrokeAlpha = true;
		}
		else if(inherited.ancestorSyntheticStrokeAlpha)
		{
			finalStrokeOpacity = nextState.strokeChannelOpacity;
			emitStrokeOpacityOverride = true;
			nextState.ancestorSyntheticStrokeAlpha = false;
		}
	}
	else if(strokeOpIt != resolved.constEnd() && strokeOpIt->numericOpacity.has_value() && inherited.ancestorSyntheticStrokeAlpha)
	{
		return false;
	}

	if(isGraphicsElement(node.tag))
	{
		if(!nextState.fillGradientId.isEmpty()
		   && !validateGradientReferenceTransform(doc, node.cumulativeTransform, nextState.fillGradientId))
		{
			return false;
		}
		if(!nextState.strokeGradientId.isEmpty()
		   && !validateGradientReferenceTransform(doc, node.cumulativeTransform, nextState.strokeGradientId))
		{
			return false;
		}
	}

	const auto stopIt = resolved.constFind(u"stop-color"_s);
	const auto stopOpIt = resolved.constFind(u"stop-opacity"_s);
	if(stopIt != resolved.constEnd() && stopIt->paint.has_value() && stopIt->paint->alpha < 1.0)
	{
		const double baseStopOp = (stopOpIt != resolved.constEnd() && stopOpIt->numericOpacity.has_value())
			? *stopOpIt->numericOpacity
			: 1.0;
		finalStopOpacity = baseStopOp * stopIt->paint->alpha;
		emitStopOpacityOverride = true;
	}

	for(const QString& key : std::as_const(propOrder))
	{
		if(key == u"fill-opacity" && emitFillOpacityOverride)
		{
			continue;
		}
		if(key == u"stroke-opacity" && emitStrokeOpacityOverride)
		{
			continue;
		}
		if(key == u"stop-opacity" && emitStopOpacityOverride)
		{
			continue;
		}
		node.resolvedAttrs.append({key, resolved.value(key).normalized});
	}
	if(emitFillOpacityOverride)
	{
		node.resolvedAttrs.append({u"fill-opacity"_s, formatNumber(finalFillOpacity)});
	}
	if(emitStrokeOpacityOverride)
	{
		node.resolvedAttrs.append({u"stroke-opacity"_s, formatNumber(finalStrokeOpacity)});
	}
	if(emitStopOpacityOverride)
	{
		node.resolvedAttrs.append({u"stop-opacity"_s, formatNumber(finalStopOpacity)});
	}

	const QList<qsizetype> childrenCopy = node.children;
	for(const qsizetype childIdx : childrenCopy)
	{
		if(!applyStaticStylesNode(doc, childIdx, nextState, stylePropApplications))
		{
			return false;
		}
	}
	return true;
}

bool applyStaticStyles(StaticSvg& doc)
{
	if(doc.nodes.isEmpty())
	{
		return false;
	}
	qsizetype stylePropApplications = 0;
	return applyStaticStylesNode(doc, 0, InheritedPaintState{}, stylePropApplications);
}

void writeNode(const StaticSvg& doc, qsizetype nodeIdx, QXmlStreamWriter& writer)
{
	const SvgNode& node = doc.nodes.at(nodeIdx);
	if(node.isText)
	{
		writer.writeCharacters(node.text);
		return;
	}
	if(node.tag == u"style")
	{
		return; // never emit raw <style> into final static SVG
	}

	if(nodeIdx == 0)
	{
		writer.writeDefaultNamespace(SvgNamespace);
		writer.writeStartElement(SvgNamespace, u"svg"_s);
		writer.writeAttribute(u"width"_s, formatNumber(doc.dims.logicalSize.width()));
		writer.writeAttribute(u"height"_s, formatNumber(doc.dims.logicalSize.height()));
		writer.writeAttribute(u"viewBox"_s, u"%1 %2 %3 %4"_s
			.arg(formatNumber(doc.dims.vbMinX),
			     formatNumber(doc.dims.vbMinY),
			     formatNumber(doc.dims.vbWidth),
			     formatNumber(doc.dims.vbHeight)));
	}
	else
	{
		writer.writeStartElement(SvgNamespace, node.tag);
	}

	for(const auto& [k, v] : node.geometryAttrs)
	{
		writer.writeAttribute(k, v);
	}
	for(const auto& [k, v] : node.resolvedAttrs)
	{
		writer.writeAttribute(k, v);
	}
	for(const qsizetype childIdx : node.children)
	{
		writeNode(doc, childIdx, writer);
	}
	writer.writeEndElement();
}

QByteArray writeStaticSvg(const StaticSvg& doc)
{
	QByteArray out;
	QXmlStreamWriter writer(&out);
	writer.setAutoFormatting(false);
	writeNode(doc, 0, writer);
	if(writer.hasError() || out.isEmpty() || out.size() > MaxSvgOutputBytes)
	{
		return {};
	}
	return out;
}

bool isVisibleStreamingTag(QStringView name)
{
	return name == u"rect" || name == u"circle" || name == u"ellipse" || name == u"line"
		|| name == u"polyline" || name == u"polygon" || name == u"path" || name == u"text";
}

bool isDeferredStreamingContainer(QStringView name)
{
	return name == u"defs" || name == u"style" || name == u"linearGradient" || name == u"radialGradient";
}

bool isXmlNameStart(QChar ch)
{
	return isAsciiLetter(ch) || ch == u'_';
}

bool isXmlNameChar(QChar ch)
{
	return isAsciiLetter(ch) || isAsciiDigit(ch) || ch == u'_' || ch == u'-' || ch == u'.' || ch == u':';
}

} // namespace

MermaidRenderResult prepareSvgPreview(QStringView source)
{
	auto doc = readStaticSvg(source);
	if(!doc.has_value())
	{
		return failResult();
	}
	if(!applyStaticStyles(*doc))
	{
		return failResult();
	}
	QByteArray bytes = writeStaticSvg(*doc);
	if(bytes.isEmpty())
	{
		return failResult();
	}

	QSvgRenderer probe;
	if(!loadStaticSvgRenderer(probe, bytes, DiagramKind::StaticSvg))
	{
		return failResult();
	}
	return {true, std::move(bytes), doc->dims.logicalSize, {}};
}

std::optional<QString> completeSvgStreamingPrefix(QStringView source)
{
	if(source.isEmpty() || source.size() > MaxSvgSourceBytes || hasForbiddenCodeUnits(source))
	{
		return std::nullopt;
	}
	if(utf8ByteCount(source) > MaxSvgSourceBytes)
	{
		return std::nullopt;
	}
	if(containsForbiddenMarkup(source))
	{
		return std::nullopt;
	}

	qsizetype pos = 0;
	const qsizetype len = source.size();
	if(pos < len && source.at(pos) == QChar(0xFEFF))
	{
		++pos;
	}
	const qsizetype contentStart = pos;
	while(pos < len && source.at(pos).isSpace())
	{
		++pos;
	}

	// Optional leading XML declaration: <?xml ... ?>
	if(pos + 5 <= len && source.sliced(pos, 5) == u"<?xml"
	   && (pos + 5 == len || source.at(pos + 5).isSpace() || source.at(pos + 5) == u'?'))
	{
		const qsizetype endDecl = source.indexOf(u"?>"_s, pos + 5);
		if(endDecl < 0)
		{
			return std::nullopt;
		}
		pos = endDecl + 2;
		while(pos < len && source.at(pos).isSpace())
		{
			++pos;
		}
	}

	// Must begin with `<svg` followed by whitespace, `>`, or `/`.
	if(pos + 4 > len || source.sliced(pos, 4) != u"<svg")
	{
		return std::nullopt;
	}
	if(pos + 4 < len)
	{
		const QChar nextCh = source.at(pos + 4);
		if(!nextCh.isSpace() && nextCh != u'>' && nextCh != u'/')
		{
			return std::nullopt;
		}
	}

	QList<QString> openStack;
	int deferredDepth = 0;
	bool hasVisibleElement = false;
	bool rootClosed = false;
	qsizetype lastCompletePos = -1;

	while(pos < len)
	{
		const qsizetype lt = source.indexOf(u'<', pos);
		if(lt < 0)
		{
			break;
		}
		if(lt + 1 >= len)
		{
			break; // trailing '<'
		}
		if(lt + 4 <= len && source.sliced(lt, 4) == u"<!--")
		{
			const qsizetype endComment = source.indexOf(u"-->"_s, lt + 4);
			if(endComment < 0)
			{
				break; // unclosed comment -> truncate at lastCompletePos
			}
			pos = endComment + 3;
			lastCompletePos = pos;
			continue;
		}
		if(lt + 9 <= len && source.sliced(lt, 9) == u"<![CDATA[")
		{
			const qsizetype endCdata = source.indexOf(u"]]>"_s, lt + 9);
			if(endCdata < 0)
			{
				break; // unclosed CDATA -> truncate at lastCompletePos
			}
			pos = endCdata + 3;
			lastCompletePos = pos;
			continue;
		}
		const QChar afterLt = source.at(lt + 1);
		if(afterLt == u'!' || afterLt == u'?')
		{
			return std::nullopt; // DTD / ENTITY / PI forbidden
		}

		// Scan tag until unquoted '>'.
		qsizetype tagEnd = lt + 1;
		QChar quote{};
		bool foundClose = false;
		while(tagEnd < len)
		{
			const QChar ch = source.at(tagEnd);
			if(quote.isNull())
			{
				if(ch == u'"' || ch == u'\'')
				{
					quote = ch;
				}
				else if(ch == u'>')
				{
					foundClose = true;
					break;
				}
				else if(ch == u'<')
				{
					return std::nullopt; // malformed unclosed '<' inside tag
				}
			}
			else if(ch == quote)
			{
				quote = QChar{};
			}
			++tagEnd;
		}
		if(!foundClose)
		{
			break; // incomplete trailing tag or attribute quote -> truncate at lastCompletePos
		}

		const QStringView inner = source.sliced(lt + 1, tagEnd - (lt + 1)).trimmed();
		if(inner.isEmpty())
		{
			return std::nullopt;
		}

		if(inner.startsWith(u'/'))
		{
			const QStringView closeName = inner.sliced(1).trimmed();
			if(closeName.isEmpty() || openStack.isEmpty() || openStack.last() != closeName)
			{
				return std::nullopt;
			}
			openStack.removeLast();
			if(isDeferredStreamingContainer(closeName))
			{
				--deferredDepth;
			}
			else if(deferredDepth == 0 && isVisibleStreamingTag(closeName))
			{
				hasVisibleElement = true;
			}
			if(openStack.isEmpty())
			{
				rootClosed = true;
			}
		}
		else
		{
			if(rootClosed)
			{
				return std::nullopt;
			}
			const bool selfClosing = inner.endsWith(u'/');
			qsizetype nameEnd = 0;
			if(!isXmlNameStart(inner.at(0)))
			{
				return std::nullopt;
			}
			while(nameEnd < inner.size() && isXmlNameChar(inner.at(nameEnd)))
			{
				++nameEnd;
			}
			const QStringView tagName = inner.sliced(0, nameEnd);
			if(!isAllowedElementName(tagName))
			{
				return std::nullopt;
			}
			if(selfClosing)
			{
				if(openStack.isEmpty() && tagName == u"svg")
				{
					rootClosed = true;
				}
				else if(deferredDepth == 0 && isVisibleStreamingTag(tagName))
				{
					hasVisibleElement = true;
				}
			}
			else
			{
				if(openStack.size() >= MaxDepth)
				{
					return std::nullopt;
				}
				openStack.append(tagName.toString());
				if(isDeferredStreamingContainer(tagName))
				{
					++deferredDepth;
				}
			}
		}

		pos = tagEnd + 1;
		lastCompletePos = pos;
	}

	if(lastCompletePos <= contentStart || !hasVisibleElement || deferredDepth > 0)
	{
		return std::nullopt;
	}
	for(const QString& openTag : std::as_const(openStack))
	{
		if(isDeferredStreamingContainer(openTag))
		{
			return std::nullopt;
		}
	}

	QString candidate = source.sliced(contentStart, lastCompletePos - contentStart).toString();
	if(!rootClosed)
	{
		for(qsizetype i = openStack.size() - 1; i >= 0; --i)
		{
			candidate += u"</"_s + openStack.at(i) + u'>';
		}
	}
	return candidate;
}

} // namespace refgui::mermaid
