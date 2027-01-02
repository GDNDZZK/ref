#include "mermaid/mermaid_image_provider.h"
#include "mermaid/mermaid_renderer.h"
#include "mermaid/svg_preview.h"
#include <QColor>
#include <QCoreApplication>
#include <QElapsedTimer>
#include <QImage>
#include <QPainter>
#include <QQuickTextureFactory>
#include <QRectF>
#include <QSet>
#include <QSignalSpy>
#include <QStringList>
#include <QXmlStreamReader>
#include <QtTest>

#include <cmath>
#include <memory>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;
using namespace refgui::mermaid;

namespace
{

constexpr int IdleReclaimTimeoutMs = 80;
constexpr int LongIdleTimeoutMs = 5000;
constexpr int AsyncWaitTimeoutMs = 5000;
constexpr int LargeBackdropWidth = 600;
constexpr int LargeBackdropHeight = 400;
constexpr int CornerInsetPx = 10;

MermaidTheme lightTheme()
{
	return {
		.bg = u"#ffffff"_s,
		.fg = u"#1d1d1f"_s,
		.line = u"#222222"_s,
		.accent = u"#356889"_s,
		.muted = u"#6b6d75"_s,
		.surface = u"#f1f1ef"_s,
		.surfaceAlt = u"#e7e7e4"_s,
		.border = u"#c8c8c4"_s,
		.error = u"#d23f45"_s,
		.fontFamily = u"Inter, sans-serif"_s,
		.fontFamilyMono = u"JetBrains Mono, monospace"_s,
	};
}

MermaidTheme darkTheme()
{
	return {
		.bg = u"#16171a"_s,
		.fg = u"#e6e6e9"_s,
		.line = u"#e6e6e9"_s,
		.accent = u"#7aa2f7"_s,
		.muted = u"#8e909a"_s,
		.surface = u"#1f2024"_s,
		.surfaceAlt = u"#292a2f"_s,
		.border = u"#2d2f35"_s,
		.error = u"#ec6f73"_s,
		.fontFamily = u"Inter, sans-serif"_s,
		.fontFamilyMono = u"JetBrains Mono, monospace"_s,
	};
}

QVariantMap themeVariantMap(const MermaidTheme& theme)
{
	return {
		{u"bg"_s, theme.bg},
		{u"fg"_s, theme.fg},
		{u"line"_s, theme.line},
		{u"accent"_s, theme.accent},
		{u"muted"_s, theme.muted},
		{u"surface"_s, theme.surface},
		{u"surfaceAlt"_s, theme.surfaceAlt},
		{u"border"_s, theme.border},
		{u"error"_s, theme.error},
		{u"fontFamily"_s, theme.fontFamily},
		{u"fontFamilyMono"_s, theme.fontFamilyMono},
	};
}

QString keyFromUrl(const QString& url)
{
	const QString prefix = u"image://mermaid/"_s;
	return url.startsWith(prefix) ? url.sliced(prefix.size()) : url;
}

struct ParsedSvgText
{
	QString text;
	QString x;
	QString y;
	QString textAnchor;
	QString fill;
	QString fontWeight;
	QString fontSize;
	QString style;
};

QList<ParsedSvgText> parseSvgTexts(const QByteArray& svg)
{
	QList<ParsedSvgText> items;
	QXmlStreamReader xml(svg);
	while(!xml.atEnd())
	{
		if(xml.readNext() == QXmlStreamReader::StartElement && xml.name() == u"text"_s)
		{
			const QXmlStreamAttributes attrs = xml.attributes();
			ParsedSvgText item;
			item.x = attrs.value(u"x"_s).toString();
			item.y = attrs.value(u"y"_s).toString();
			item.textAnchor = attrs.value(u"text-anchor"_s).toString();
			item.fill = attrs.value(u"fill"_s).toString();
			item.fontWeight = attrs.value(u"font-weight"_s).toString();
			item.fontSize = attrs.value(u"font-size"_s).toString();
			item.style = attrs.value(u"style"_s).toString();
			item.text = xml.readElementText(QXmlStreamReader::IncludeChildElements);
			items.push_back(std::move(item));
		}
	}
	return items;
}

bool hasLoneSurrogate(const QString& text)
{
	const qsizetype len = text.size();
	for(qsizetype i = 0; i < len; ++i)
	{
		const QChar ch = text.at(i);
		if(ch.isHighSurrogate() && i + 1 < len && text.at(i + 1).isLowSurrogate())
		{
			++i;
			continue;
		}
		if(ch.isSurrogate())
		{
			return true;
		}
	}
	return false;
}

} // namespace

class TstMermaid : public QObject
{
	Q_OBJECT

private slots:
	void postProcessSvgResolvesVarsColorMixRxAndBackdrop()
	{
		const MermaidTheme theme = lightTheme();
		const QString raw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 50\" "
			"style=\"max-width:100%;height:auto;--_bg:var(--pele-bg,#fff);--_fg:var(--pele-fg,#000);"
			"--_r:var(--pele-radius,4px);--_tw:var(--pele-title-weight,bold)\">"
			"<rect fill=\"var(--_s)\" stroke=\"var(--_b)\" style=\"rx:var(--_r)\" />"
			"<path stroke=\"var(--_l)\" fill=\"var(--_c)\" />"
			"<circle fill=\"var(--_a)\" stroke=\"var(--pele-critical,#e45756)\" />"
			"<circle fill=\"var(--pele-series-1,#4c78a8)\" />"
			"<text fill=\"var(--_m)\" font-family=\"var(--_fm)\" font-weight=\"var(--_hw)\">--_keep:text</text>"
			"<text font-weight=\"var(--_w)\">bold</text>"
			"<rect fill=\"color-mix(in srgb, #ff0000 50%, #0000ff)\" />"
			"<rect fill=\"color-mix(in srgb, #fff 25%, #000)\" />"
			"<rect fill=\"color-mix(in srgb, #ff0000 50%, transparent)\" />"
			"<rect fill=\"color-mix(in srgb, var(--_a) 50%, var(--_bg))\" />"
			"<rect fill=\"color-mix(in srgb, badcolor 50%, #000)\" />"
			"<rect fill=\"color-mix(in srgb, #ff0000 150%, #000)\" />"
			"<rect x=\"1\" y=\"1\" width=\"8\" height=\"8\" style=\"rx:8px;fill:#fff;\" />"
			"<svg class=\"pele-icon\"></svg>"
			"</svg>"_s;

		const QString out = QString::fromUtf8(postProcessSvg(raw, theme));

		QVERIFY(!out.contains(u"var(--_"_s));
		QVERIFY(!out.contains(u"var(--pele-"_s));
		QVERIFY(!out.contains(u"--_bg:"_s));
		QVERIFY(!out.contains(u"--_fg:"_s));
		QVERIFY(out.contains(u"max-width:100%;height:auto"_s));
		QVERIFY(out.contains(u"fill=\"%1\""_s.arg(theme.surface)));
		QVERIFY(out.contains(u"stroke=\"%1\""_s.arg(theme.border)));
		QVERIFY(out.contains(u"stroke=\"%1\""_s.arg(theme.line)));
		QVERIFY(out.contains(u"fill=\"%1\""_s.arg(theme.accent)));
		QVERIFY(out.contains(u"fill=\"%1\""_s.arg(theme.surfaceAlt)));
		QVERIFY(out.contains(u"stroke=\"%1\""_s.arg(theme.error)));
		QVERIFY(out.contains(u"fill=\"#4c78a8\""_s));
		QVERIFY(out.contains(u"fill=\"%1\""_s.arg(theme.muted)));
		QVERIFY(out.contains(u"font-family=\"%1\""_s.arg(theme.fontFamilyMono)));
		QVERIFY(out.contains(u"font-weight=\"bold\""_s));
		QVERIFY(out.contains(u"--_keep:text"_s));
		QVERIFY(out.contains(u"fill=\"#800080\""_s));
		QVERIFY(out.contains(u"fill=\"#404040\""_s));
		QVERIFY(out.contains(u"fill=\"#ff8080\""_s));
		QVERIFY(out.contains(u"fill=\"#f3f3f2\""_s));
		QVERIFY(out.contains(u"fill=\"color-mix(in srgb, badcolor 50%, #000)\""_s));
		QVERIFY(out.contains(u"fill=\"color-mix(in srgb, #ff0000 150%, #000)\""_s));
		QVERIFY(out.contains(u"rx=\"4\" ry=\"4\""_s));
		QVERIFY(out.contains(u"<rect x=\"1\" y=\"1\" width=\"8\" height=\"8\" style=\"fill:#fff\" rx=\"8\" ry=\"8\" />"_s));
		QVERIFY(out.contains(u"font-family=\"%1\""_s.arg(theme.fontFamily)));
		QVERIFY(out.contains(u"font-size=\"16\""_s));
		const QString backdrop = u"<rect x=\"0\" y=\"0\" width=\"100\" height=\"50\" fill=\"%1\" />"_s.arg(theme.bg);
		QCOMPARE(out.count(backdrop), 1);
		QVERIFY(!out.contains(u"width=\"100%\""_s));
	}

	void largeSvgBackdropFillsFullCanvasWithout100x100Artifact()
	{
		const MermaidTheme theme = lightTheme();
		const QColor expectedBg(theme.bg);
		const QString viewBoxRaw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 600 400\">"_s
			u"<circle cx=\"300\" cy=\"200\" r=\"20\" fill=\"#356889\" />"_s
			u"</svg>"_s;
		const QByteArray viewBoxSvg = postProcessSvg(viewBoxRaw, theme);
		const QString viewBoxOut = QString::fromUtf8(viewBoxSvg);
		QVERIFY(!viewBoxOut.contains(u"width=\"100%\""_s));
		QVERIFY(viewBoxOut.contains(u"<rect x=\"0\" y=\"0\" width=\"600\" height=\"400\" fill=\"%1\" />"_s.arg(theme.bg)));

		const QImage viewBoxImg = rasterizeMermaidSvg(
			viewBoxSvg, QSizeF(LargeBackdropWidth, LargeBackdropHeight), 1.0, {});
		QCOMPARE(viewBoxImg.size(), QSize(LargeBackdropWidth, LargeBackdropHeight));
		QCOMPARE(viewBoxImg.pixelColor(CornerInsetPx, CornerInsetPx), expectedBg);
		QCOMPARE(viewBoxImg.pixelColor(LargeBackdropWidth - CornerInsetPx, LargeBackdropHeight - CornerInsetPx), expectedBg);

		const QString pxSizeRaw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"600px\" height=\"400px\">"_s
			u"<circle cx=\"300\" cy=\"200\" r=\"20\" fill=\"#356889\" />"_s
			u"</svg>"_s;
		const QByteArray pxSizeSvg = postProcessSvg(pxSizeRaw, theme);
		const QString pxSizeOut = QString::fromUtf8(pxSizeSvg);
		QVERIFY(!pxSizeOut.contains(u"width=\"100%\""_s));
		QVERIFY(pxSizeOut.contains(u"<rect x=\"0\" y=\"0\" width=\"600\" height=\"400\" fill=\"%1\" />"_s.arg(theme.bg)));

		const QImage pxSizeImg = rasterizeMermaidSvg(
			pxSizeSvg, QSizeF(LargeBackdropWidth, LargeBackdropHeight), 1.0, {});
		QCOMPARE(pxSizeImg.size(), QSize(LargeBackdropWidth, LargeBackdropHeight));
		QCOMPARE(pxSizeImg.pixelColor(CornerInsetPx, CornerInsetPx), expectedBg);
		QCOMPARE(pxSizeImg.pixelColor(LargeBackdropWidth - CornerInsetPx, LargeBackdropHeight - CornerInsetPx), expectedBg);

		const QString unknownSizeRaw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100%\" height=\"100%\">"_s
			u"<circle cx=\"50\" cy=\"50\" r=\"10\" fill=\"#356889\" />"_s
			u"</svg>"_s;
		const QString unknownOut = QString::fromUtf8(postProcessSvg(unknownSizeRaw, theme));
		QVERIFY(!unknownOut.contains(u"<rect "_s));
		QVERIFY(!unknownOut.contains(u"height=\"100%\" fill="_s));
	}

	void rendersChineseFlowchartAndSequenceDiagram()
	{
		MermaidRenderer renderer;
		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		const MermaidTheme theme = lightTheme();

		const MermaidRenderResult flowchart = renderer.renderSync(
			u"flowchart TD\n  A[开始] --> B[结束]"_s,
			theme);
		QVERIFY2(flowchart.ok, qPrintable(flowchart.error));
		QVERIFY(flowchart.logicalSize.width() > 0.0);
		QVERIFY(flowchart.logicalSize.height() > 0.0);
		const QString flowchartSvg = QString::fromUtf8(flowchart.svg);
		QVERIFY(flowchartSvg.contains(u"<svg"_s));
		QVERIFY(flowchartSvg.contains(u"开始"_s));
		QVERIFY(flowchartSvg.contains(u"结束"_s));
		QVERIFY(!flowchartSvg.contains(u"var(--_"_s));
		QVERIFY(!flowchartSvg.contains(u"style=\"rx:"_s));

		const QImage flowImg = rasterizeMermaidSvg(flowchart.svg, flowchart.logicalSize, 2.0, {});
		QVERIFY(!flowImg.isNull());
		QVERIFY(flowImg.width() > 0);
		QVERIFY(flowImg.height() > 0);
		QCOMPARE(flowImg.devicePixelRatio(), 2.0);

		const MermaidRenderResult sequence = renderer.renderSync(
			u"sequenceDiagram\n  Alice->>Bob: 你好"_s,
			theme);
		QVERIFY2(sequence.ok, qPrintable(sequence.error));
		const QString sequenceSvg = QString::fromUtf8(sequence.svg);
		QVERIFY(sequenceSvg.contains(u"Alice"_s));
		QVERIFY(sequenceSvg.contains(u"Bob"_s));
		QVERIFY(sequenceSvg.contains(u"你好"_s));
		QVERIFY(!sequenceSvg.contains(u"var(--_"_s));

		const QImage seqImg = rasterizeMermaidSvg(sequence.svg, sequence.logicalSize, 1.0, {});
		QVERIFY(!seqImg.isNull());
		QVERIFY(seqImg.width() > 0);
		QVERIFY(seqImg.height() > 0);
	}

	void exportsSafeDiagramAndRaster()
	{
		// 1. Safe Mermaid SVG with marker, gradient, internal url(#id), xml:space, and root style hints.
		const QByteArray safeProcessed = QByteArrayLiteral(
			"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200 100\" width=\"200\" height=\"100\" "
			"class=\"pele-diagram\" role=\"graphics-document document\" aria-roledescription=\"flowchart\" "
			"style=\"max-width:100%;height:auto;color:#1d1d1f;direction:ltr;font-family:Inter, sans-serif;text-transform:none\">"
			"<rect x=\"0\" y=\"0\" width=\"200\" height=\"100\" fill=\"#ffffff\" />"
			"<defs>"
			"<marker id=\"arrow-head\" viewBox=\"0 0 10 10\" refX=\"8\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto\">"
			"<path d=\"M 0 0 L 10 5 L 0 10 z\" fill=\"#222222\" />"
			"</marker>"
			"<linearGradient id=\"node-grad\" x1=\"0%\" y1=\"0%\" x2=\"100%\" y2=\"0%\">"
			"<stop offset=\"0%\" stop-color=\"#f1f1ef\" />"
			"<stop offset=\"100%\" stop-color=\"#e7e7e4\" />"
			"</linearGradient>"
			"</defs>"
			"<g data-id=\"A\" transform=\"translate(10, 10)\">"
			"<rect x=\"0\" y=\"0\" width=\"80\" height=\"40\" rx=\"4\" ry=\"4\" fill=\"url(#node-grad)\" stroke=\"#c8c8c4\" />"
			"<path d=\"M 80 20 L 140 20\" fill=\"none\" stroke=\"#222222\" stroke-width=\"1.5\" marker-end=\"url(#arrow-head)\" />"
			"<text x=\"40\" y=\"24\" text-anchor=\"middle\" xml:space=\"preserve\" style=\"font-weight:bold;fill:#1d1d1f\">中文 &amp; 标签</text>"
			"</g>"
			"</svg>");
		const std::optional<QByteArray> exported = safeMermaidExport(safeProcessed);
		QVERIFY(exported.has_value());
		const QString exportedText = QString::fromUtf8(*exported);
		QVERIFY(exportedText.contains(u"<svg"_s));
		QVERIFY(exportedText.contains(u"<marker"_s));
		QVERIFY(exportedText.contains(u"marker-end=\"url(#arrow-head)\""_s));
		QVERIFY(exportedText.contains(u"fill=\"url(#node-grad)\""_s));
		QVERIFY(exportedText.contains(u"font-weight=\"bold\""_s));
		QVERIFY(exportedText.contains(u"中文 &amp; 标签"_s));
		QVERIFY(!exportedText.contains(u"style="_s));
		QVERIFY(!exportedText.contains(u"<script"_s));
		// 2. Reject dangerous payloads.
		const QList<QByteArray> dangerousPayloads = {
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><script>alert(1)</script></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\" onload=\"alert(1)\"><rect width=\"10\" height=\"10\"/></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\" onclick=\"evil()\"/></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><foreignObject width=\"10\" height=\"10\"><div>hi</div></foreignObject></svg>"),
			QByteArrayLiteral("<!DOCTYPE svg [<!ENTITY x \"y\">]><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\"/></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><a href=\"https://example.com\"><rect width=\"10\" height=\"10\"/></a></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><image href=\"https://example.com/a.png\" width=\"10\" height=\"10\"/></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\"><animate attributeName=\"x\" from=\"0\" to=\"5\" dur=\"1s\"/></rect></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\" fill=\"url(https://evil.test/x#g)\"/></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\" fill=\"url(#missing)\"/></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><style>rect{fill:red}</style><rect width=\"10\" height=\"10\"/></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\" style=\"background-image:url(https://evil.test/x)\"/></svg>"),
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:x=\"http://evil.test/ns\" viewBox=\"0 0 10 10\"><x:bad/></svg>"),
		};
		for(const QByteArray& bad : dangerousPayloads)
		{
			QVERIFY2(!safeMermaidExport(bad).has_value(), bad.constData());
		}

		// 3. 2x rasterization dimensions and corner pixel backdrop compositing (light and dark).
		const QString transparentSvg =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 320 180\" width=\"320\" height=\"180\">"
			u"<rect x=\"100\" y=\"50\" width=\"120\" height=\"80\" fill=\"#356889\"/>"
			u"</svg>"_s;
		const MermaidRenderResult staticRes = prepareSvgPreview(transparentSvg);
		QVERIFY2(staticRes.ok, qPrintable(staticRes.error));
		QCOMPARE(staticRes.logicalSize, QSizeF(320.0, 180.0));

		auto compositeAt2x = [&](const QColor& backdrop, QString& err) {
			QImage img = rasterizeMermaidSvg(staticRes.svg, staticRes.logicalSize, 2.0, {}, &err, DiagramKind::StaticSvg);
			if(img.isNull())
			{
				return img;
			}
			img.setDevicePixelRatio(1.0);
			QPainter painter(&img);
			painter.setCompositionMode(QPainter::CompositionMode_DestinationOver);
			painter.fillRect(img.rect(), backdrop);
			painter.end();
			return img;
		};

		const QColor lightBg(u"#fafaf9"_s);
		QString lightErr;
		const QImage lightImg = compositeAt2x(lightBg, lightErr);
		QVERIFY2(!lightImg.isNull(), qPrintable(lightErr));
		QCOMPARE(lightImg.size(), QSize(640, 360));
		QCOMPARE(lightImg.pixelColor(2, 2), lightBg);
		QCOMPARE(lightImg.pixelColor(637, 357), lightBg);
		QCOMPARE(lightImg.pixelColor(320, 180), QColor(0x35, 0x68, 0x89));

		const QColor darkBg(u"#16171a"_s);
		QString darkErr;
		const QImage darkImg = compositeAt2x(darkBg, darkErr);
		QVERIFY2(!darkImg.isNull(), qPrintable(darkErr));
		QCOMPARE(darkImg.size(), QSize(640, 360));
		QCOMPARE(darkImg.pixelColor(2, 2), darkBg);
		QCOMPARE(darkImg.pixelColor(637, 357), darkBg);
		QCOMPARE(darkImg.pixelColor(320, 180), QColor(0x35, 0x68, 0x89));

		// 4. Oversized diagram (> 4096 max edge at 2x) scales down proportionally.
		const QByteArray hugeSvg = QByteArrayLiteral(
			"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 3000 1500\" width=\"3000\" height=\"1500\">"
			"<rect x=\"0\" y=\"0\" width=\"3000\" height=\"1500\" fill=\"#ffffff\"/>"
			"</svg>");
		QVERIFY(safeMermaidExport(hugeSvg).has_value());
		QString hugeErr;
		const QImage hugeImg = rasterizeMermaidSvg(hugeSvg, QSizeF(3000.0, 1500.0), 2.0, {}, &hugeErr, DiagramKind::Mermaid);
		QVERIFY2(!hugeImg.isNull(), qPrintable(hugeErr));
		QCOMPARE(hugeImg.size(), QSize(4096, 2048));
		// 5. Real Mermaid diagrams from pele pass safeMermaidExport when the bundle is embedded.
		MermaidRenderer renderer;
		if(renderer.isAvailable())
		{
			for(const MermaidTheme& theme : {lightTheme(), darkTheme()})
			{
				const MermaidRenderResult flow = renderer.renderSync(u"flowchart TD\n  A[开始] --> B[结束]"_s, theme);
				QVERIFY2(flow.ok, qPrintable(flow.error));
				const std::optional<QByteArray> flowSafe = safeMermaidExport(flow.svg);
				QVERIFY(flowSafe.has_value());
				QVERIFY(QString::fromUtf8(*flowSafe).contains(u"开始"_s));
				QVERIFY(!flowSafe->contains("style="));
				const QImage flowImg = rasterizeMermaidSvg(*flowSafe, flow.logicalSize, 2.0, {});
				QVERIFY(!flowImg.isNull());

				const MermaidRenderResult seq = renderer.renderSync(u"sequenceDiagram\n  Alice->>Bob: 你好"_s, theme);
				QVERIFY2(seq.ok, qPrintable(seq.error));
				const std::optional<QByteArray> seqSafe = safeMermaidExport(seq.svg);
				QVERIFY(seqSafe.has_value());
				QVERIFY(QString::fromUtf8(*seqSafe).contains(u"你好"_s));
			}
		}
	}

	void returnsErrorOnInvalidSyntax()
	{
		MermaidRenderer renderer;
		const MermaidTheme theme = lightTheme();

		const MermaidRenderResult emptyRes = renderer.renderSync(u"   \n  "_s, theme);
		QVERIFY(!emptyRes.ok);
		QVERIFY(!emptyRes.error.isEmpty());

		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		const MermaidRenderResult invalidRes = renderer.renderSync(u"not a valid mermaid diagram %%%%"_s, theme);
		QVERIFY(!invalidRes.ok);
		QVERIFY(!invalidRes.error.isEmpty());
	}

	void lazyInitAndIdleReclamation()
	{
		MermaidRenderer renderer;
		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}
		QVERIFY(!renderer.isEngineActive());
		renderer.setIdleTimeoutMs(LongIdleTimeoutMs);

		const MermaidTheme theme = lightTheme();
		const MermaidRenderResult first = renderer.renderSync(u"flowchart LR\n  A --> B"_s, theme);
		QVERIFY2(first.ok, qPrintable(first.error));
		QVERIFY(renderer.isEngineActive());

		// Shrinking the timeout after rendering must wake the idle worker and reclaim QJSEngine.
		renderer.setIdleTimeoutMs(IdleReclaimTimeoutMs);
		QTRY_VERIFY_WITH_TIMEOUT(!renderer.isEngineActive(), AsyncWaitTimeoutMs);

		const MermaidRenderResult second = renderer.renderSync(u"flowchart LR\n  B --> C"_s, theme);
		QVERIFY2(second.ok, qPrintable(second.error));
		QVERIFY(renderer.isEngineActive());
		QVERIFY(second.svg.contains("<svg"));

		QTRY_VERIFY_WITH_TIMEOUT(!renderer.isEngineActive(), AsyncWaitTimeoutMs);
	}

	void imageProviderCachesAndServesValidImage()
	{
		MermaidService service;
		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		MermaidImageProvider provider(&service);
		const QVariantMap theme = themeVariantMap(lightTheme());
		const QString url = service.urlFor(u"flowchart TD\n  Start --> End"_s, theme);
		QVERIFY(url.startsWith(u"image://mermaid/"_s));
		const QString id = keyFromUrl(url);

		std::unique_ptr<QQuickImageResponse> first(provider.requestImageResponse(id, QSize()));
		QVERIFY(first != nullptr);
		QSignalSpy firstSpy(first.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(firstSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY2(first->errorString().isEmpty(), qPrintable(first->errorString()));
		std::unique_ptr<QQuickTextureFactory> firstTex(first->textureFactory());
		QVERIFY(firstTex != nullptr);
		QVERIFY(!firstTex->image().isNull());
		QVERIFY(service.errorFor(url).isEmpty());

		// Second request for the same key hits the cache and serves a valid image.
		std::unique_ptr<QQuickImageResponse> second(provider.requestImageResponse(id, QSize(320, 240)));
		QVERIFY(second != nullptr);
		QSignalSpy secondSpy(second.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(secondSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY2(second->errorString().isEmpty(), qPrintable(second->errorString()));
		std::unique_ptr<QQuickTextureFactory> secondTex(second->textureFactory());
		QVERIFY(secondTex != nullptr);
		QVERIFY(!secondTex->image().isNull());

		const QString scaledUrl = service.urlFor(u"flowchart TD\n  Start --> End"_s, theme, 2.5);
		QVERIFY(scaledUrl.contains(u"?dpr=2.500"_s));
		QCOMPARE(MermaidService::keyForUrl(scaledUrl), id);
		std::unique_ptr<QQuickImageResponse> scaledResp(provider.requestImageResponse(keyFromUrl(scaledUrl), QSize()));
		QVERIFY(scaledResp != nullptr);
		QSignalSpy scaledSpy(scaledResp.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(scaledSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY2(scaledResp->errorString().isEmpty(), qPrintable(scaledResp->errorString()));
		std::unique_ptr<QQuickTextureFactory> scaledTex(scaledResp->textureFactory());
		QVERIFY(scaledTex != nullptr);
		QCOMPARE(scaledTex->image().devicePixelRatio(), 2.5);
		// Invalid Mermaid source emits diagramFailed and populates errorFor().
		QSignalSpy failedSpy(&service, &MermaidService::diagramFailed);
		const QString badUrl = service.urlFor(u"not a valid mermaid diagram %%%%"_s, theme);
		std::unique_ptr<QQuickImageResponse> badResp(provider.requestImageResponse(keyFromUrl(badUrl), QSize()));
		QSignalSpy badSpy(badResp.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(badSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY(!badResp->errorString().isEmpty());
		QVERIFY(!service.errorFor(badUrl).isEmpty());
		QCOMPARE(failedSpy.count(), 1);

		// Cancelling an in-flight response finishes cleanly without leaks or UAF.
		const QString cancelUrl = service.urlFor(u"flowchart LR\n  X --> Y"_s, theme);
		std::unique_ptr<QQuickImageResponse> cancelled(provider.requestImageResponse(keyFromUrl(cancelUrl), QSize()));
		QSignalSpy cancelSpy(cancelled.get(), &QQuickImageResponse::finished);
		cancelled->cancel();
		QCOMPARE(cancelSpy.count(), 1);
		QCOMPARE(cancelled->errorString(), u"cancelled"_s);
		QTest::qWait(50);
	}

	void svgDocumentLoadsAndRendersAtZoom4x()
	{
		MermaidSvgDocument doc;
		QVERIFY(!doc.isValid());
		QVERIFY(doc.logicalSize().isEmpty());
		QVERIFY(!doc.load({}, {}));
		QVERIFY(!doc.load(QByteArrayLiteral("not svg"), {}));
		QVERIFY(!doc.isValid());

		const QByteArray svg = QByteArrayLiteral(
			"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 120 80\">"
			"<rect width=\"120\" height=\"80\" fill=\"#ffffff\"/>"
			"<rect x=\"40\" y=\"30\" width=\"40\" height=\"20\" fill=\"#356889\"/>"
			"</svg>");
		QVERIFY(doc.load(svg, {}));
		QVERIFY(doc.isValid());
		QCOMPARE(doc.logicalSize(), QSizeF(120.0, 80.0));

		MermaidSvgDocument moved(std::move(doc));
		QVERIFY(moved.isValid());
		QCOMPARE(moved.logicalSize(), QSizeF(120.0, 80.0));

		// Render at 4x zoom into a fixed 240x160 viewport at dpr=2.0 (480x320 physical pixels).
		QImage viewportImg(480, 320, QImage::Format_ARGB32_Premultiplied);
		viewportImg.setDevicePixelRatio(2.0);
		viewportImg.fill(Qt::transparent);
		{
			QPainter painter(&viewportImg);
			moved.render(&painter, QRectF(-120.0, -80.0, 480.0, 320.0));
		}
		QCOMPARE(viewportImg.pixelColor(240, 160), QColor(0x35, 0x68, 0x89));
		QCOMPARE(viewportImg.pixelColor(84, 84), QColor(0x35, 0x68, 0x89));
		QCOMPARE(viewportImg.pixelColor(76, 76), QColor(0xff, 0xff, 0xff));
		QCOMPARE(viewportImg.pixelColor(20, 20), QColor(0xff, 0xff, 0xff));
		QCOMPARE(viewportImg.pixelColor(460, 300), QColor(0xff, 0xff, 0xff));

		QVERIFY(moved.load(svg, QSizeF(240.0, 160.0)));
		QCOMPARE(moved.logicalSize(), QSizeF(240.0, 160.0));
		moved.clear();
		QVERIFY(!moved.isValid());
		QVERIFY(moved.logicalSize().isEmpty());
	}

	void serviceUrlHelpersLookupAndRequestRenderByUrl()
	{
		QCOMPARE(MermaidService::keyForUrl(u"image://mermaid/abc123"_s), u"abc123"_s);
		QVERIFY(MermaidService::keyForUrl(u"image://mermaid/"_s).isEmpty());
		QVERIFY(MermaidService::keyForUrl(u"image://chatimage/s/1"_s).isEmpty());
		QVERIFY(MermaidService::keyForUrl(u"abc123"_s).isEmpty());
		QVERIFY(MermaidService::keyForUrl(QString{}).isEmpty());

		MermaidService service;
		const QVariantMap theme = themeVariantMap(lightTheme());
		const QString url = service.urlFor(u"flowchart TD\n  Start --> End"_s, theme);
		QVERIFY(url.startsWith(u"image://mermaid/"_s));
		QVERIFY(!service.lookupCachedByUrl(url).has_value());
		QVERIFY(!service.lookupCachedByUrl(u"image://chatimage/s/1"_s).has_value());
		QVERIFY(!service.lookupCachedByUrl(QString{}).has_value());

		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		QSignalSpy finishedSpy(&service, &MermaidService::diagramFinished);
		service.requestRenderByUrl(url);
		QTRY_COMPARE_WITH_TIMEOUT(finishedSpy.count(), 1, AsyncWaitTimeoutMs);
		const std::optional<MermaidService::CachedEntry> cached = service.lookupCachedByUrl(url);
		QVERIFY(cached.has_value());
		QVERIFY2(cached->ok, qPrintable(cached->error));
		QVERIFY(!cached->svg.isEmpty());
		QVERIFY(cached->logicalSize.width() > 0.0 && cached->logicalSize.height() > 0.0);

		MermaidSvgDocument doc;
		QVERIFY(doc.load(cached->svg, cached->logicalSize));
		QVERIFY(doc.isValid());
	}

	void postProcessSvgSplitsMultilineTspansAndNormalizesInlineStyles()
	{
		const MermaidTheme theme = lightTheme();
		const QString raw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 400 260\" "
			"style=\"max-width:100%;height:auto;font:16px sans-serif;font-family:Inter, sans-serif\">"
			"<text x=\"100\" y=\"40\" text-anchor=\"middle\" fill=\"#1d1d1f\">"
			"<tspan x=\"100\" y=\"30\">第一行 &amp; A</tspan>"
			"<tspan x=\"100\" y=\"50\">第二行 &lt;B&gt;</tspan>"
			"</text>"
			"<text x=\"100\" y=\"80\" text-anchor=\"middle\">"
			"<tspan x=\"100\" y=\"80\">Hello </tspan><tspan font-weight=\"bold\">World</tspan>"
			"</text>"
			"<text x=\"100\" y=\"110\" text-anchor=\"middle\">"
			"<tspan x=\"24\" y=\"110\" text-anchor=\"start\">IconLabel</tspan>"
			"</text>"
			"<text x=\"50\" y=\"150\" font-size=\"16\">"
			"<tspan x=\"50\" y=\"150\" baseline-shift=\"sub\" font-size=\"smaller\">sub</tspan>"
			"<tspan x=\"50\" y=\"180\" baseline-shift=\"super\" font-size=\"smaller\">sup</tspan>"
			"</text>"
			"<svg class=\"pele-icon\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\">"
			"<path d=\"M0 0L10 10\" />"
			"</svg>"
			"</svg>"_s;

		const QByteArray svgBytes = postProcessSvg(raw, theme);
		const QString out = QString::fromUtf8(svgBytes);

		QVERIFY(!out.contains(u"<tspan"_s));
		QVERIFY(!out.contains(u"baseline-shift"_s));
		QVERIFY(!out.contains(u"smaller"_s));
		QVERIFY(!out.contains(u"font:16px sans-serif"_s));
		QVERIFY(out.contains(u"max-width:100%;height:auto"_s));
		QVERIFY(out.contains(u"font-family:Inter, sans-serif"_s));
		QVERIFY(!out.contains(u"currentColor"_s));
		QVERIFY(out.contains(u"stroke=\"%1\""_s.arg(theme.fg)));
		QVERIFY(out.contains(u"第一行 &amp; A"_s));
		QVERIFY(out.contains(u"第二行 &lt;B&gt;"_s));
		QVERIFY(out.contains(u"font-size=\"12.8\""_s));

		const QList<ParsedSvgText> texts = parseSvgTexts(svgBytes);
		QCOMPARE(texts.size(), static_cast<qsizetype>(7));
		QCOMPARE(texts.at(0).text, u"第一行 & A"_s);
		QCOMPARE(texts.at(0).x, u"100"_s);
		QCOMPARE(texts.at(0).y, u"30"_s);
		QCOMPARE(texts.at(0).textAnchor, u"middle"_s);
		QCOMPARE(texts.at(0).fill, u"#1d1d1f"_s);
		QCOMPARE(texts.at(1).text, u"第二行 <B>"_s);
		QCOMPARE(texts.at(1).x, u"100"_s);
		QCOMPARE(texts.at(1).y, u"50"_s);
		QCOMPARE(texts.at(1).textAnchor, u"middle"_s);
		QCOMPARE(texts.at(1).fill, u"#1d1d1f"_s);

		QCOMPARE(texts.at(2).text, u"Hello "_s);
		QCOMPARE(texts.at(2).textAnchor, u"start"_s);
		QCOMPARE(texts.at(3).text, u"World"_s);
		QCOMPARE(texts.at(3).textAnchor, u"start"_s);
		QCOMPARE(texts.at(3).fontWeight, u"bold"_s);
		bool okX1 = false;
		bool okX2 = false;
		const double x1 = texts.at(2).x.toDouble(&okX1);
		const double x2 = texts.at(3).x.toDouble(&okX2);
		QVERIFY(okX1 && okX2);
		QVERIFY(x2 > x1);

		QCOMPARE(texts.at(4).text, u"IconLabel"_s);
		QCOMPARE(texts.at(4).x, u"24"_s);
		QCOMPARE(texts.at(4).y, u"110"_s);
		QCOMPARE(texts.at(4).textAnchor, u"start"_s);

		QCOMPARE(texts.at(5).text, u"sub"_s);
		QCOMPARE(texts.at(5).fontSize, u"12.8"_s);
		QCOMPARE(texts.at(5).y, u"154"_s);
		QCOMPARE(texts.at(6).text, u"sup"_s);
		QCOMPARE(texts.at(6).fontSize, u"12.8"_s);
		QCOMPARE(texts.at(6).y, u"174.4"_s);

		const QImage img = rasterizeMermaidSvg(svgBytes, QSizeF(400.0, 260.0), 1.0, {});
		QVERIFY(!img.isNull());
	}

	void rendersMultilineChineseNodeWithoutTspanCollapse()
	{
		MermaidRenderer renderer;
		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		const MermaidTheme theme = lightTheme();
		const MermaidRenderResult explicitRes = renderer.renderSync(
			u"flowchart TD\n  A[\"第一行中文标题<br/>第二行补充说明<br/>第三行结束\"] --> B[完成]"_s,
			theme);
		QVERIFY2(explicitRes.ok, qPrintable(explicitRes.error));
		const QString explicitSvg = QString::fromUtf8(explicitRes.svg);
		QVERIFY(!explicitSvg.contains(u"<tspan"_s));
		QVERIFY(explicitSvg.contains(u"第一行中文标题"_s));
		QVERIFY(explicitSvg.contains(u"第二行补充说明"_s));
		QVERIFY(explicitSvg.contains(u"第三行结束"_s));
		QVERIFY(explicitSvg.contains(u"完成"_s));

		const QList<ParsedSvgText> explicitTexts = parseSvgTexts(explicitRes.svg);
		QList<double> explicitYs;
		const QStringList expectedLines = {u"第一行中文标题"_s, u"第二行补充说明"_s, u"第三行结束"_s};
		for(const QString& expected : expectedLines)
		{
			double foundY = 0.0;
			bool found = false;
			for(const ParsedSvgText& item : explicitTexts)
			{
				if(item.text.trimmed() == expected)
				{
					bool okY = false;
					foundY = item.y.toDouble(&okY);
					found = okY && std::isfinite(foundY);
					break;
				}
			}
			QVERIFY2(found, qPrintable(expected));
			explicitYs.push_back(foundY);
		}
		QCOMPARE(explicitYs.size(), static_cast<qsizetype>(3));
		QVERIFY(explicitYs.at(0) < explicitYs.at(1));
		QVERIFY(explicitYs.at(1) < explicitYs.at(2));

		const QImage explicitImg = rasterizeMermaidSvg(explicitRes.svg, explicitRes.logicalSize, 1.0, {});
		QVERIFY(!explicitImg.isNull());
		QVERIFY(explicitImg.width() > 0 && explicitImg.height() > 0);

		const MermaidRenderResult wrappedRes = renderer.renderSync(
			u"flowchart TD\n  A[\"这是一个用于验证中文自动换行与字体宽度测量一致性的超长节点标签文本内容示例\"] --> B[完成]"_s,
			theme);
		QVERIFY2(wrappedRes.ok, qPrintable(wrappedRes.error));
		const QString wrappedSvg = QString::fromUtf8(wrappedRes.svg);
		QVERIFY(!wrappedSvg.contains(u"<tspan"_s));
		QVERIFY(wrappedSvg.contains(u"完成"_s));

		const QList<ParsedSvgText> wrappedTexts = parseSvgTexts(wrappedRes.svg);
		QSet<QString> wrappedYs;
		for(const ParsedSvgText& item : wrappedTexts)
		{
			const QString trimmed = item.text.trimmed();
			if(!trimmed.isEmpty() && trimmed != u"完成"_s && !item.y.isEmpty())
			{
				wrappedYs.insert(item.y);
			}
		}
		QVERIFY(wrappedYs.size() >= 2);

		const QImage wrappedImg = rasterizeMermaidSvg(wrappedRes.svg, wrappedRes.logicalSize, 1.0, {});
		QVERIFY(!wrappedImg.isNull());
		QVERIFY(wrappedImg.width() > 0 && wrappedImg.height() > 0);
	}

	void postProcessSvgResolvesChainedCurrentColorAndPreservesTextContent()
	{
		const MermaidTheme theme = lightTheme();
		const QString raw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200 100\">"_s
			u"<path style=\"fill:currentColor;stroke:currentColor\" d=\"M0 0L10 10\" />"_s
			u"<text x=\"10\" y=\"20\" fill=\"currentColor\">set stroke='currentColor'</text>"_s
			u"</svg>"_s;

		const QByteArray svgBytes = postProcessSvg(raw, theme);
		const QString out = QString::fromUtf8(svgBytes);
		QVERIFY(out.contains(u"style=\"fill:%1;stroke:%1\""_s.arg(theme.fg)));
		QVERIFY(out.contains(u"fill=\"%1\""_s.arg(theme.fg)));
		QVERIFY(out.contains(u">set stroke='currentColor'</text>"_s));
		QVERIFY(!out.contains(u"style=\"fill:currentColor"_s));

		QXmlStreamReader xml(svgBytes);
		while(!xml.atEnd())
		{
			xml.readNext();
		}
		QVERIFY2(!xml.hasError(), qPrintable(xml.errorString()));
		const QImage img = rasterizeMermaidSvg(svgBytes, QSizeF(200.0, 100.0), 1.0, {});
		QVERIFY(!img.isNull());
	}

	void postProcessSvgPreservesSingleQuotesWhenStrippingRootFontShorthand()
	{
		const MermaidTheme theme = lightTheme();
		const QString raw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200 100\" "_s
			u"style='font:16px sans-serif;font-family:\"Noto Sans\", sans-serif'>"_s
			u"<circle cx=\"20\" cy=\"20\" r=\"5\" fill=\"#356889\" />"_s
			u"</svg>"_s;

		const QByteArray svgBytes = postProcessSvg(raw, theme);
		const QString out = QString::fromUtf8(svgBytes);
		QVERIFY(!out.contains(u"font:16px sans-serif"_s));
		QVERIFY(out.contains(u"style='font-family:\"Noto Sans\", sans-serif'"_s));

		QXmlStreamReader xml(svgBytes);
		while(!xml.atEnd())
		{
			xml.readNext();
		}
		QVERIFY2(!xml.hasError(), qPrintable(xml.errorString()));
		const QImage img = rasterizeMermaidSvg(svgBytes, QSizeF(200.0, 100.0), 1.0, {});
		QVERIFY(!img.isNull());
	}

	void postProcessSvgInheritsGroupFontSizeAndOverridesParentStyle()
	{
		const MermaidTheme theme = lightTheme();
		const QString group14Raw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200 100\">"_s
			u"<g font-size=\"14\">"_s
			u"<text x=\"50\" y=\"20\" text-anchor=\"middle\"><tspan x=\"50\" y=\"20\">A </tspan><tspan font-weight=\"bold\">B</tspan></text>"_s
			u"<text x=\"50\" y=\"40\"><tspan x=\"50\" y=\"40\" baseline-shift=\"sub\" font-size=\"smaller\">sub</tspan></text>"_s
			u"</g>"_s
			u"</svg>"_s;
		const QString default16Raw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200 100\">"_s
			u"<text x=\"50\" y=\"20\" text-anchor=\"middle\"><tspan x=\"50\" y=\"20\">A </tspan><tspan font-weight=\"bold\">B</tspan></text>"_s
			u"</svg>"_s;

		const QList<ParsedSvgText> texts14 = parseSvgTexts(postProcessSvg(group14Raw, theme));
		const QList<ParsedSvgText> texts16 = parseSvgTexts(postProcessSvg(default16Raw, theme));
		QCOMPARE(texts14.size(), static_cast<qsizetype>(3));
		QCOMPARE(texts16.size(), static_cast<qsizetype>(2));
		QCOMPARE(texts14.at(0).text, u"A "_s);
		QCOMPARE(texts14.at(1).text, u"B"_s);
		QCOMPARE(texts14.at(1).fontWeight, u"bold"_s);
		QCOMPARE(texts14.at(2).text, u"sub"_s);
		QCOMPARE(texts14.at(2).fontSize, u"11.2"_s);

		bool ok14A = false;
		bool ok14B = false;
		bool ok16A = false;
		bool ok16B = false;
		const double x14A = texts14.at(0).x.toDouble(&ok14A);
		const double x14B = texts14.at(1).x.toDouble(&ok14B);
		const double x16A = texts16.at(0).x.toDouble(&ok16A);
		const double x16B = texts16.at(1).x.toDouble(&ok16B);
		QVERIFY(ok14A && ok14B && ok16A && ok16B);
		QVERIFY((x14B - x14A) > 0.0);
		QVERIFY((x14B - x14A) < (x16B - x16A));
		QVERIFY(x14A > x16A);

		const QString styleOverrideRaw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 240 160\">"_s
			u"<text x=\"20\" y=\"30\" style=\"fill:#ff0000\"><tspan fill=\"#0000ff\">Blue</tspan></text>"_s
			u"<text x=\"20\" y=\"60\" style=\"fill:#ff0000;font-weight:bold\"><tspan x=\"20\" y=\"60\" fill=\"#0000ff\">Blue </tspan><tspan>Red</tspan></text>"_s
			u"<text x=\"10\" y=\"80\"><tspan x=\"50\" y=\"90\"><tspan y=\"110\">Nested</tspan></tspan></text>"_s
			u"<text x=\"50px\" y=\"130px\" text-anchor=\"middle\"><tspan x=\"50px\" y=\"130px\">A </tspan><tspan font-weight=\"bold\">B</tspan></text>"_s
			u"</svg>"_s;
		const QByteArray overrideBytes = postProcessSvg(styleOverrideRaw, theme);
		const QString overrideOut = QString::fromUtf8(overrideBytes);
		QVERIFY(!overrideOut.contains(u"<tspan"_s));
		const QList<ParsedSvgText> overrideTexts = parseSvgTexts(overrideBytes);
		QCOMPARE(overrideTexts.size(), static_cast<qsizetype>(6));
		QCOMPARE(overrideTexts.at(0).text, u"Blue"_s);
		QCOMPARE(overrideTexts.at(0).fill, u"#0000ff"_s);
		QVERIFY(!overrideTexts.at(0).style.contains(u"fill:"_s, Qt::CaseInsensitive));
		QCOMPARE(overrideTexts.at(1).text, u"Blue "_s);
		QCOMPARE(overrideTexts.at(1).fill, u"#0000ff"_s);
		QVERIFY(!overrideTexts.at(1).style.contains(u"fill:"_s, Qt::CaseInsensitive));
		QVERIFY(overrideTexts.at(1).style.contains(u"font-weight:bold"_s, Qt::CaseInsensitive));
		QCOMPARE(overrideTexts.at(2).text, u"Red"_s);
		QVERIFY(overrideTexts.at(2).fill.isEmpty());
		QVERIFY(overrideTexts.at(2).style.contains(u"fill:#ff0000"_s, Qt::CaseInsensitive));
		QCOMPARE(overrideTexts.at(3).text, u"Nested"_s);
		QCOMPARE(overrideTexts.at(3).x, u"50"_s);
		QCOMPARE(overrideTexts.at(3).y, u"110"_s);
		QCOMPARE(overrideTexts.at(4).text, u"A "_s);
		QCOMPARE(overrideTexts.at(4).y, u"130"_s);
		QCOMPARE(overrideTexts.at(5).text, u"B"_s);
		QCOMPARE(overrideTexts.at(5).y, u"130"_s);
		QCOMPARE(overrideTexts.at(5).fontWeight, u"bold"_s);

		const QString fallbackRaw =
			u"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200 100\">"_s
			u"<text x=\"50%\" y=\"20\"><tspan font-weight=\"bold\">Bold </tspan><tspan>Normal</tspan></text>"_s
			u"</svg>"_s;
		const QByteArray fallbackBytes = postProcessSvg(fallbackRaw, theme);
		QXmlStreamReader fallbackXml(fallbackBytes);
		QString outerWeight;
		QStringList spanWeights;
		while(!fallbackXml.atEnd())
		{
			if(fallbackXml.readNext() == QXmlStreamReader::StartElement)
			{
				if(fallbackXml.name() == u"text"_s)
				{
					outerWeight = fallbackXml.attributes().value(u"font-weight"_s).toString();
				}
				else if(fallbackXml.name() == u"tspan"_s)
				{
					spanWeights.push_back(fallbackXml.attributes().value(u"font-weight"_s).toString());
				}
			}
		}
		QVERIFY2(!fallbackXml.hasError(), qPrintable(fallbackXml.errorString()));
		QVERIFY(outerWeight.isEmpty());
		QCOMPARE(spanWeights.size(), static_cast<qsizetype>(2));
		QCOMPARE(spanWeights.at(0), u"bold"_s);
		QVERIFY(spanWeights.at(1).isEmpty());
	}

	void rasterizeDiagnosticsAndUnknownKeyErrorPropagation()
	{
		QString error;
		const QImage emptyImg = rasterizeMermaidSvg({}, QSizeF(100.0, 50.0), 1.0, {}, &error);
		QVERIFY(emptyImg.isNull());
		QCOMPARE(error, u"Empty Mermaid SVG"_s);

		error.clear();
		const QImage invalidXmlImg = rasterizeMermaidSvg(
			QByteArrayLiteral("<svg><rect></svg>"), QSizeF(100.0, 50.0), 1.0, {}, &error);
		QVERIFY(invalidXmlImg.isNull());
		QVERIFY(!error.isEmpty());

		error.clear();
		const QImage rejectedXmlImg = rasterizeMermaidSvg(
			QByteArrayLiteral("<notSvg/>"), QSizeF(100.0, 50.0), 1.0, {}, &error);
		QVERIFY(rejectedXmlImg.isNull());
		QVERIFY(!error.isEmpty());

		error.clear();
		const QImage emptySizeImg = rasterizeMermaidSvg(
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"0\" height=\"0\" viewBox=\"0 0 0 0\"/>"),
			{},
			1.0,
			{},
			&error);
		QVERIFY(emptySizeImg.isNull());
		QVERIFY(!error.isEmpty());

		error = u"stale error"_s;
		const QImage validImg = rasterizeMermaidSvg(
			QByteArrayLiteral("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 20 10\"><rect width=\"20\" height=\"10\" fill=\"#ffffff\"/></svg>"),
			QSizeF(20.0, 10.0),
			1.0,
			{},
			&error);
		QVERIFY(!validImg.isNull());
		QVERIFY(error.isEmpty());

		MermaidService service;
		MermaidImageProvider provider(&service);
		QSignalSpy failedSpy(&service, &MermaidService::diagramFailed);

		const QString unknownKey = u"0123456789abcdef0123456789abcdef"_s;
		const QString unknownUrl = u"image://mermaid/"_s + unknownKey;
		std::unique_ptr<QQuickImageResponse> unknownResp(provider.requestImageResponse(unknownKey, QSize()));
		QVERIFY(unknownResp != nullptr);
		QSignalSpy unknownSpy(unknownResp.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(unknownSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY(!unknownResp->errorString().isEmpty());
		QVERIFY(!service.errorFor(unknownUrl).isEmpty());
		QCOMPARE(service.errorFor(unknownUrl), unknownResp->errorString());
		QCOMPARE(failedSpy.count(), 1);
		QVERIFY(!service.lookupCachedByUrl(unknownUrl).has_value());

		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		const QString validUrl = service.urlFor(u"flowchart TD\n  A --> B"_s, themeVariantMap(lightTheme()));
		std::unique_ptr<QQuickImageResponse> validResp(provider.requestImageResponse(keyFromUrl(validUrl), QSize()));
		QVERIFY(validResp != nullptr);
		QSignalSpy validSpy(validResp.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(validSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY2(validResp->errorString().isEmpty(), qPrintable(validResp->errorString()));
		QVERIFY(service.errorFor(validUrl).isEmpty());
	}

	void rendersReportedFlowchartWithWrappingSubgraphAndThemes()
	{
		MermaidRenderer renderer;
		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		const QString source =
			u"flowchart TD\n"_s
			u"    A[\"用户发起对话请求<br/>包含多行显式换行与中英文 Mixed Text 展示\"] --> B[\"这是一段故意写得很长的连续中文节点文本用于触发自动换行并验证字体宽度测量与边框居中对齐效果\"]\n"_s
			u"    B -->|\"**路由判断**: 检查 *proxy* 配置\"| C{\"代理策略选择<br/>system / none / custom\"}\n"_s
			u"    C -->|\"系统默认\"| D[\"跟随系统代理与环境变量<br/>支持 HTTP 与 SOCKS5h\"]\n"_s
			u"    C -->|\"直连模式\"| E[\"绕过所有系统与环境变量代理<br/>直接建立目标连接\"]\n"_s
			u"    C -->|\"自定义 URL\"| F[\"使用指定代理地址<br/>socks5h://127.0.0.1:1080\"]\n"_s
			u"\n"_s
			u"    subgraph Renderer[\"GUI Mermaid SVG 渲染管线\"]\n"_s
			u"        D --> G[\"QJSEngine + pele@1.13.0<br/>注入 QFontMetricsF 文本测量\"]\n"_s
			u"        E --> G\n"_s
			u"        F --> G\n"_s
			u"        G --> H[\"postProcessSvg 归一化<br/>展开多行 tspan · 修正背景矩形\"]\n"_s
			u"    end"_s;

		for(const MermaidTheme& theme : {lightTheme(), darkTheme()})
		{
			const MermaidRenderResult res = renderer.renderSync(source, theme);
			QVERIFY2(res.ok, qPrintable(res.error));

			QXmlStreamReader xml(res.svg);
			while(!xml.atEnd())
			{
				xml.readNext();
			}
			QVERIFY2(!xml.hasError(),
			         qPrintable(u"XML error at line %1, column %2: %3"_s
			                    .arg(xml.lineNumber())
			                    .arg(xml.columnNumber())
			                    .arg(xml.errorString())));

			const QString svg = QString::fromUtf8(res.svg);
			QVERIFY(!svg.contains(u"<tspan"_s));
			QVERIFY(!svg.contains(u"var(--_"_s));
			QVERIFY(!svg.contains(u"color-mix("_s));

			QString rasterError;
			const QImage img = rasterizeMermaidSvg(res.svg, res.logicalSize, 2.0, {}, &rasterError);
			QVERIFY2(!img.isNull(), qPrintable(rasterError));
			QVERIFY(img.width() > 0 && img.height() > 0);
			QCOMPARE(img.devicePixelRatio(), 2.0);
		}
	}

	void trialCoalescesPerOwner()
	{
		MermaidService service;
		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		QObject owner;
		const QVariantMap theme = themeVariantMap(lightTheme());
		const QStringList sources = {
			u"flowchart TD\n  A1 --> B1\nX"_s,
			u"flowchart TD\n  A2 --> B2\nX"_s,
			u"flowchart TD\n  A3 --> B3\nX"_s,
			u"flowchart TD\n  A4 --> B4\nX"_s,
			u"flowchart TD\n  A5 --> B5\nX"_s,
		};
		const QString firstUrl = service.urlFor(MermaidService::completeMermaidPrefix(sources.first()), theme, 1.0);
		const QString fifthUrl = service.urlFor(MermaidService::completeMermaidPrefix(sources.last()), theme, 1.0);
		QSignalSpy trialSpy(&service, &MermaidService::trialFinished);
		for(const QString& source : sources)
		{
			service.requestTrial(&owner, source, theme, 1.0);
		}
		QTRY_COMPARE_WITH_TIMEOUT(trialSpy.count(), 2, AsyncWaitTimeoutMs);
		QTest::qWait(100);
		QCOMPARE(trialSpy.count(), 2);
		QCOMPARE(trialSpy.at(0).at(0).value<QObject*>(), &owner);
		QCOMPARE(trialSpy.at(0).at(1).toString(), firstUrl);
		QCOMPARE(trialSpy.at(0).at(2).toBool(), true);
		QCOMPARE(trialSpy.at(1).at(0).value<QObject*>(), &owner);
		QCOMPARE(trialSpy.at(1).at(1).toString(), fifthUrl);
		QCOMPARE(trialSpy.at(1).at(2).toBool(), true);
		for(qsizetype i = 1; i < sources.size() - 1; ++i)
		{
			const QString skippedUrl = service.urlFor(MermaidService::completeMermaidPrefix(sources.at(i)), theme, 1.0);
			QVERIFY(!service.lookupCachedByUrl(skippedUrl).has_value());
		}
	}

	void trialFailureNotCached()
	{
		MermaidService service;
		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		QObject owner;
		const QVariantMap theme = themeVariantMap(lightTheme());
		const QString badSource = u"not a valid mermaid diagram %%%%\nline2\nline3"_s;
		const QString prefix = MermaidService::completeMermaidPrefix(badSource);
		QVERIFY(!prefix.isEmpty());
		const QString url = service.urlFor(prefix, theme, 1.0);
		const QString key = MermaidService::keyForUrl(url);
		QSignalSpy trialSpy(&service, &MermaidService::trialFinished);
		QSignalSpy failedSpy(&service, &MermaidService::diagramFailed);
		service.requestTrial(&owner, badSource, theme, 1.0);
		QTRY_COMPARE_WITH_TIMEOUT(trialSpy.count(), 1, AsyncWaitTimeoutMs);
		QCOMPARE(trialSpy.at(0).at(0).value<QObject*>(), &owner);
		QCOMPARE(trialSpy.at(0).at(1).toString(), url);
		QCOMPARE(trialSpy.at(0).at(2).toBool(), false);
		QCOMPARE(failedSpy.count(), 0);
		QVERIFY(service.errorFor(url).isEmpty());
		QVERIFY(!service.lookupCached(key).has_value());
	}

	void requestRenderDuringTrialRecordsFailure()
	{
		MermaidService service;
		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		QObject owner;
		const QVariantMap theme = themeVariantMap(lightTheme());
		const QString badSource = u"not a valid mermaid diagram %%%%\nline2\nline3"_s;
		const QString prefix = MermaidService::completeMermaidPrefix(badSource);
		QVERIFY(!prefix.isEmpty());
		const QString url = service.urlFor(prefix, theme, 1.0);
		const QString key = MermaidService::keyForUrl(url);
		QSignalSpy trialSpy(&service, &MermaidService::trialFinished);
		QSignalSpy failedSpy(&service, &MermaidService::diagramFailed);
		QSignalSpy finishedSpy(&service, &MermaidService::diagramFinished);
		service.requestTrial(&owner, badSource, theme, 1.0);
		service.requestRender(key);
		QTRY_COMPARE_WITH_TIMEOUT(trialSpy.count(), 1, AsyncWaitTimeoutMs);
		QTRY_COMPARE_WITH_TIMEOUT(finishedSpy.count(), 1, AsyncWaitTimeoutMs);
		QCOMPARE(trialSpy.at(0).at(2).toBool(), false);
		QCOMPARE(failedSpy.count(), 1);
		QVERIFY(!service.errorFor(url).isEmpty());
		const std::optional<MermaidService::CachedEntry> cached = service.lookupCached(key);
		QVERIFY(cached.has_value());
		QVERIFY(!cached->ok);
	}

	void ownerDestroyedBeforeFinish()
	{
		MermaidService service;
		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		QSignalSpy trialSpy(&service, &MermaidService::trialFinished);
		QSignalSpy finishedSpy(&service, &MermaidService::diagramFinished);
		auto owner = std::make_unique<QObject>();
		service.requestTrial(owner.get(), u"flowchart TD\n  Start --> End\nMore"_s, themeVariantMap(lightTheme()), 1.0);
		owner.reset();
		QTRY_COMPARE_WITH_TIMEOUT(finishedSpy.count(), 1, AsyncWaitTimeoutMs);
		QTest::qWait(50);
		QCOMPARE(trialSpy.count(), 0);
	}

	void ownerDestroyedAfterCachedTrial()
	{
		MermaidService service;
		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		const QVariantMap theme = themeVariantMap(lightTheme());
		const QString prefix = u"flowchart TD\n  CacheA --> CacheB"_s;
		const QString url = service.urlFor(prefix, theme, 1.0);
		QSignalSpy finishedSpy(&service, &MermaidService::diagramFinished);
		service.requestRenderByUrl(url);
		QTRY_COMPARE_WITH_TIMEOUT(finishedSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY(service.lookupCachedByUrl(url).has_value());

		QSignalSpy trialSpy(&service, &MermaidService::trialFinished);
		auto owner = std::make_unique<QObject>();
		service.requestTrial(owner.get(), prefix + u"\nTrailing"_s, theme, 1.0);
		owner.reset();
		QCoreApplication::processEvents();
		QTest::qWait(50);
		QCOMPARE(trialSpy.count(), 0);
	}

	void completeMermaidPrefixVectors()
	{
		QCOMPARE(MermaidService::completeMermaidPrefix(u"a"_s), QString());
		QCOMPARE(MermaidService::completeMermaidPrefix(u"graph TD\nA-->B"_s), QString());
		QCOMPARE(MermaidService::completeMermaidPrefix(u"graph TD\nA-->B\nC"_s), u"graph TD\nA-->B"_s);
		QCOMPARE(MermaidService::completeMermaidPrefix(u"graph TD\n\nA"_s), QString());
		QCOMPARE(MermaidService::completeMermaidPrefix(u"a\n\nb"_s), QString());

		MermaidService service;
		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		QObject owner;
		QSignalSpy trialSpy(&service, &MermaidService::trialFinished);
		QSignalSpy failedSpy(&service, &MermaidService::diagramFailed);
		QSignalSpy finishedSpy(&service, &MermaidService::diagramFinished);
		service.requestTrial(&owner, u"graph TD\nA-->B"_s, themeVariantMap(lightTheme()), 1.0);
		QTest::qWait(100);
		QCOMPARE(trialSpy.count(), 0);
		QCOMPARE(failedSpy.count(), 0);
		QCOMPARE(finishedSpy.count(), 0);
	}

	void rendersAstralEmojiFlowchartInDarkTheme()
	{
		MermaidRenderer renderer;
		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
			         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
			QSKIP("Mermaid bundle pele.global.js is not embedded");
		}

		const MermaidTheme theme = darkTheme();
		const QString source =
			u"flowchart LR\n"_s
			u"  subgraph Pipeline[\"📜 渲染管线\"]\n"_s
			u"    A[\"🧱 第一行模块<br/>🛣️ 第二行路径<br/>⚡ 第三行加速\"] --> B[\"❌ 错误分支\"]\n"_s
			u"  end"_s;

		const MermaidRenderResult res = renderer.renderSync(source, theme);
		QVERIFY2(res.ok, qPrintable(res.error));

		QXmlStreamReader xml(res.svg);
		while(!xml.atEnd())
		{
			xml.readNext();
		}
		QVERIFY2(!xml.hasError(),
		         qPrintable(u"XML error at line %1, column %2: %3"_s
		                    .arg(xml.lineNumber())
		                    .arg(xml.columnNumber())
		                    .arg(xml.errorString())));

		const QString svg = QString::fromUtf8(res.svg);
		QVERIFY(!svg.contains(u"<tspan"_s));
		QVERIFY(!svg.contains(u"var(--_"_s));
		QVERIFY(!svg.contains(u"color-mix("_s));
		QVERIFY(!hasLoneSurrogate(svg));
		QVERIFY(svg.contains(u"📜"_s));
		QVERIFY(svg.contains(u"🧱"_s));
		QVERIFY(svg.contains(u"🛣"_s));
		QVERIFY(svg.contains(u"fill=\"%1\""_s.arg(theme.surface)));
		QVERIFY(svg.contains(u"fill=\"%1\""_s.arg(theme.bg)));

		const QList<ParsedSvgText> texts = parseSvgTexts(res.svg);
		QList<double> lineYs;
		const QStringList expectedLines = {u"第一行模块"_s, u"第二行路径"_s, u"第三行加速"_s};
		for(const QString& expected : expectedLines)
		{
			double foundY = 0.0;
			bool found = false;
			for(const ParsedSvgText& item : texts)
			{
				if(item.text.trimmed().contains(expected))
				{
					bool okY = false;
					foundY = item.y.toDouble(&okY);
					found = okY && std::isfinite(foundY);
					break;
				}
			}
			QVERIFY2(found, qPrintable(expected));
			lineYs.push_back(foundY);
		}
		QCOMPARE(lineYs.size(), static_cast<qsizetype>(3));
		QVERIFY(lineYs.at(0) < lineYs.at(1));
		QVERIFY(lineYs.at(1) < lineYs.at(2));

		QString rasterError;
		const QImage img = rasterizeMermaidSvg(res.svg, res.logicalSize, 2.0, {}, &rasterError);
		QVERIFY2(!img.isNull(), qPrintable(rasterError));
		QVERIFY(img.width() > 0 && img.height() > 0);
		QCOMPARE(img.devicePixelRatio(), 2.0);
		QCOMPARE(img.pixelColor(0, 0), QColor(theme.bg));
	}

	void staticSvgPreview_data()
	{
		QTest::addColumn<QString>("source");
		QTest::addColumn<bool>("expectedOk");
		QTest::addColumn<QSizeF>("expectedSize");

		const QString sample = uR"SVG(<svg viewBox="-10 0 360 120">
  <defs>
    <style>
      .title { fill:#f0f0f2; font-family:'Noto Sans CJK SC', sans-serif; font-size:20px; font-weight:700; text-anchor:middle; }
      .note { fill:rgba(255,255,255,0.88); }
    </style>
    <linearGradient id="g"><stop offset="0" stop-color="#325aaf"/><stop offset="1" stop-color="#69429a"/></linearGradient>
  </defs>
  <rect x="10" y="8" width="320" height="50" rx="8" fill="url(#g)"/>
  <text x="170" y="40" class="title">中文标题</text>
  <text x="170" y="90" class="note" text-anchor="middle">半透明说明</text>
</svg>)SVG"_s;
		QTest::newRow("sample-cjk-gradient") << sample << true << QSizeF(360.0, 120.0);
		QTest::newRow("single-width-viewbox") << u"<svg width=\"180px\" viewBox=\"0 0 360 120\"><rect width=\"100\" height=\"50\" fill=\"red\"/></svg>"_s << true << QSizeF(180.0, 60.0);
		QTest::newRow("single-height-viewbox") << u"<svg height=\"60\" viewBox=\"0 0 360 120\"><rect width=\"100\" height=\"50\" fill=\"#0f0\"/></svg>"_s << true << QSizeF(180.0, 60.0);
		QTest::newRow("percent-with-viewbox") << u"<svg width=\"100%\" height=\"100%\" viewBox=\"0 0 200 100\"><circle cx=\"50\" cy=\"50\" r=\"20\" fill=\"blue\"/></svg>"_s << true << QSizeF(200.0, 100.0);
		QTest::newRow("dims-without-viewbox") << u"<svg width=\"120\" height=\"80\"><line x1=\"0\" y1=\"0\" x2=\"120\" y2=\"80\" stroke=\"#112233\" stroke-width=\"2\"/></svg>"_s << true << QSizeF(120.0, 80.0);
		QTest::newRow("xml-decl-and-bom") << QString(QChar(0xFEFF)) + u"<?xml version=\"1.0\" encoding=\"UTF-8\"?><svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 40 20\"><!-- comment --><text x=\"5\" y=\"15\"><![CDATA[a < b & c]]></text></svg>"_s << true << QSizeF(40.0, 20.0);
		QTest::newRow("path-arc-compact") << u"<svg viewBox=\"0 0 100 100\"><path d=\"M10 10a5,5 0 0110,10L50-5z\" fill=\"none\" stroke=\"rgb(10, 20, 30)\"/></svg>"_s << true << QSizeF(100.0, 100.0);
		QTest::newRow("font-shorthand") << u"<svg viewBox=\"0 0 120 40\"><text x=\"10\" y=\"25\" style=\"font: italic 700 16px 'Noto Sans', sans-serif\">Hi</text></svg>"_s << true << QSizeF(120.0, 40.0);
		QTest::newRow("valid-composed-transform") << u"<svg width=\"100\" height=\"100\" viewBox=\"0 0 10 10\"><g transform=\"translate(1,2) rotate(30) scale(2) skewX(15)\"><rect width=\"4\" height=\"4\" fill=\"#325aaf\"/></g></svg>"_s << true << QSizeF(100.0, 100.0);
		QTest::newRow("meet-uniform-root-scale-valid") << u"<svg width=\"1000\" height=\"1000\" viewBox=\"0 0 1 100\"><g transform=\"scale(20)\"><rect width=\"1\" height=\"10\" fill=\"#325aaf\"/></g></svg>"_s << true << QSizeF(1000.0, 1000.0);
		QTest::newRow("gradient-transform-ctm-valid") << u"<svg viewBox=\"0 0 100 100\"><defs><linearGradient id=\"g\" gradientUnits=\"userSpaceOnUse\" gradientTransform=\"scale(2)\"><stop offset=\"0\" stop-color=\"#325aaf\"/><stop offset=\"1\" stop-color=\"#69429a\"/></linearGradient></defs><rect transform=\"scale(4)\" width=\"10\" height=\"10\" fill=\"url(#g)\"/></svg>"_s << true << QSizeF(100.0, 100.0);

		// Dimension / XML rejections
		QTest::newRow("missing-dims-and-viewbox") << u"<svg><rect width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("zero-width") << u"<svg width=\"0\" height=\"10\" viewBox=\"0 0 10 10\"/>"_s << false << QSizeF();
		QTest::newRow("huge-width") << u"<svg width=\"5000\" height=\"100\" viewBox=\"0 0 5000 100\"/>"_s << false << QSizeF();
		QTest::newRow("extreme-aspect") << u"<svg viewBox=\"0 0 1000 10\"/>"_s << false << QSizeF();
		QTest::newRow("second-root") << u"<svg viewBox=\"0 0 10 10\"/><svg viewBox=\"0 0 10 10\"/>"_s << false << QSizeF();
		QTest::newRow("invalid-xml") << u"<svg viewBox=\"0 0 10 10\"><rect></svg>"_s << false << QSizeF();
		QTest::newRow("non-utf8-encoding") << u"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><svg viewBox=\"0 0 10 10\"/>"_s << false << QSizeF();
		QTest::newRow("preserve-aspect-slice") << u"<svg viewBox=\"0 0 10 10\" preserveAspectRatio=\"xMidYMid slice\"/>"_s << false << QSizeF();

		// Security rejections (must all fail before QSvgRenderer::load)
		QTest::newRow("image-href-http") << u"<svg viewBox=\"0 0 10 10\"><image href=\"https://example.com/a.png\" width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("image-xlink-file") << u"<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 10 10\"><image xlink:href=\"file:///etc/passwd\" width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("image-relative") << u"<svg viewBox=\"0 0 10 10\"><image href=\"../secret.png\" width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("image-unc") << u"<svg viewBox=\"0 0 10 10\"><image href=\"\\\\server\\share\\a.png\" width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("image-data") << u"<svg viewBox=\"0 0 10 10\"><image href=\"data:image/png;base64,AA==\" width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("image-qrc") << u"<svg viewBox=\"0 0 10 10\"><image href=\":/mermaid/pele.global.js\" width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("xml-stylesheet") << u"<?xml-stylesheet type=\"text/css\" href=\"evil.css\"?><svg viewBox=\"0 0 10 10\"/>"_s << false << QSizeF();
		QTest::newRow("doctype") << u"<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://example.com/svg.dtd\"><svg viewBox=\"0 0 10 10\"/>"_s << false << QSizeF();
		QTest::newRow("entity") << u"<!DOCTYPE svg [<!ENTITY x \"boom\">]><svg viewBox=\"0 0 10 10\"><text>&x;</text></svg>"_s << false << QSizeF();
		QTest::newRow("script") << u"<svg viewBox=\"0 0 10 10\"><script>alert(1)</script></svg>"_s << false << QSizeF();
		QTest::newRow("event-handler") << u"<svg viewBox=\"0 0 10 10\" onload=\"alert(1)\"><rect width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("foreign-object") << u"<svg viewBox=\"0 0 10 10\"><foreignObject width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("animate") << u"<svg viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\"><animate attributeName=\"x\" to=\"5\"/></rect></svg>"_s << false << QSizeF();
		QTest::newRow("use-element") << u"<svg viewBox=\"0 0 10 10\"><defs><rect id=\"r\" width=\"5\" height=\"5\"/></defs><use href=\"#r\"/></svg>"_s << false << QSizeF();
		QTest::newRow("filter-element") << u"<svg viewBox=\"0 0 10 10\"><defs><filter id=\"f\"/></defs></svg>"_s << false << QSizeF();
		QTest::newRow("nested-svg") << u"<svg viewBox=\"0 0 10 10\"><svg viewBox=\"0 0 5 5\"/></svg>"_s << false << QSizeF();
		QTest::newRow("css-import") << u"<svg viewBox=\"0 0 10 10\"><style>@import url(https://evil/a.css);</style></svg>"_s << false << QSizeF();
		QTest::newRow("css-external-url") << u"<svg viewBox=\"0 0 10 10\"><style>.a { fill: url(https://evil/a.svg#g); }</style></svg>"_s << false << QSizeF();
		QTest::newRow("css-escape") << u"<svg viewBox=\"0 0 10 10\"><style>.a { fill: \\72 ed; }</style></svg>"_s << false << QSizeF();
		QTest::newRow("bad-namespace") << u"<svg xmlns=\"http://www.w3.org/1999/xhtml\" viewBox=\"0 0 10 10\"/>"_s << false << QSizeF();
		QTest::newRow("xml-base") << u"<svg xml:base=\"https://evil/\" viewBox=\"0 0 10 10\"/>"_s << false << QSizeF();
		QTest::newRow("missing-gradient-ref") << u"<svg viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\" fill=\"url(#missing)\"/></svg>"_s << false << QSizeF();
		QTest::newRow("over-256k") << (u"<svg viewBox=\"0 0 10 10\"><text>"_s + QString(MaxSvgSourceBytes + 16, u'a') + u"</text></svg>"_s) << false << QSizeF();
		QTest::newRow("too-deep") << (u"<svg viewBox=\"0 0 10 10\">"_s + QString(u"<g>"_s).repeated(35) + QString(u"</g>"_s).repeated(35) + u"</svg>"_s) << false << QSizeF();
		// Transform matrix & tiny viewBox rejections
		QTest::newRow("skew-89-pair") << u"<svg viewBox=\"0 0 100 100\"><g transform=\"skewX(89) skewY(89)\"><rect width=\"10\" height=\"10\" fill=\"#325aaf\"/></g></svg>"_s << false << QSizeF();
		QTest::newRow("skew-88-9-pair") << u"<svg viewBox=\"0 0 100 100\"><g transform=\"skewX(88.9) skewY(88.9)\"><rect width=\"10\" height=\"10\" fill=\"#325aaf\"/></g></svg>"_s << false << QSizeF();
		QTest::newRow("matrix-singular-value-overflow") << u"<svg viewBox=\"0 0 100 100\"><rect transform=\"matrix(750, 0, 750, 0, 0, 0)\" width=\"10\" height=\"10\" fill=\"#325aaf\"/></svg>"_s << false << QSizeF();
		QTest::newRow("composed-matrix-overflow") << u"<svg viewBox=\"0 0 100 100\"><g transform=\"matrix(100, 100, 100, 100, 0, 0)\"><rect transform=\"matrix(60, 0, 0, 60, 0, 0)\" width=\"10\" height=\"10\" fill=\"#325aaf\"/></g></svg>"_s << false << QSizeF();
		QTest::newRow("root-viewbox-composed-matrix-overflow") << u"<svg width=\"1000\" height=\"1000\" viewBox=\"0 0 1 1\"><rect transform=\"matrix(12, 0, 0, 12, 0, 0)\" width=\"1\" height=\"1\" fill=\"#325aaf\"/></svg>"_s << false << QSizeF();
		QTest::newRow("tiny-viewbox-0-00001") << u"<svg width=\"100\" height=\"100\" viewBox=\"0 0 0.00001 0.00001\"><rect width=\"1\" height=\"1\" fill=\"#325aaf\"/></svg>"_s << false << QSizeF();
		QTest::newRow("tiny-viewbox-rounds-to-zero") << u"<svg width=\"100\" height=\"100\" viewBox=\"0 0 1e-13 1e-13\"><rect width=\"1\" height=\"1\" fill=\"#325aaf\"/></svg>"_s << false << QSizeF();
		QTest::newRow("transform-format-rounding-overflow") << u"<svg viewBox=\"0 0 100 100\"><g transform=\"scale(100.00000006)\"><rect transform=\"scale(99.99999992)\" width=\"1\" height=\"1\" fill=\"#325aaf\"/></g></svg>"_s << false << QSizeF();
		QTest::newRow("transform-chain-rounding-overflow") << u"<svg viewBox=\"0 0 100 100\"><g transform=\"scale(1.0000000006e-5)\"><g transform=\"scale(1000)\"><g transform=\"scale(1000)\"><rect transform=\"scale(999.9999992)\" width=\"1\" height=\"1\" fill=\"#325aaf\"/></g></g></g></svg>"_s << false << QSizeF();
		QTest::newRow("meet-uniform-root-scale-overflow") << u"<svg width=\"1000\" height=\"1000\" viewBox=\"0 0 1 100\"><g transform=\"scale(500)\"><rect transform=\"scale(3)\" width=\"1\" height=\"10\" fill=\"#325aaf\"/></g></svg>"_s << false << QSizeF();
		QTest::newRow("gradient-transform-ctm-overflow") << u"<svg viewBox=\"0 0 100 100\"><defs><linearGradient id=\"g\" gradientUnits=\"userSpaceOnUse\" gradientTransform=\"scale(100)\"><stop offset=\"0\" stop-color=\"#325aaf\"/><stop offset=\"1\" stop-color=\"#69429a\"/></linearGradient></defs><rect transform=\"scale(200)\" width=\"10\" height=\"10\" fill=\"url(#g)\"/></svg>"_s << false << QSizeF();
		QTest::newRow("gradient-transform-style-rule-overflow") << u"<svg viewBox=\"0 0 100 100\"><defs><style>.g { fill: url(#g); }</style><linearGradient id=\"g\" gradientUnits=\"userSpaceOnUse\" gradientTransform=\"scale(100)\"><stop offset=\"0\" stop-color=\"#325aaf\"/></linearGradient></defs><rect class=\"g\" transform=\"scale(200)\" width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
		QTest::newRow("gradient-transform-inline-stroke-overflow") << u"<svg viewBox=\"0 0 100 100\"><defs><linearGradient id=\"g\" gradientUnits=\"userSpaceOnUse\" gradientTransform=\"scale(100)\"><stop offset=\"0\" stop-color=\"#325aaf\"/></linearGradient></defs><rect transform=\"scale(200)\" style=\"stroke: url(#g)\" width=\"10\" height=\"10\"/></svg>"_s << false << QSizeF();
	}

	void staticSvgPreview()
	{
		QFETCH(QString, source);
		QFETCH(bool, expectedOk);
		QFETCH(QSizeF, expectedSize);

		const MermaidRenderResult res = prepareSvgPreview(source);
		QCOMPARE(res.ok, expectedOk);
		if(!expectedOk)
		{
			QVERIFY(res.svg.isEmpty());
			QCOMPARE(res.error, u"SVG preview unavailable"_s);
			return;
		}
		QCOMPARE(res.logicalSize, expectedSize);
		const QString out = QString::fromUtf8(res.svg);
		QVERIFY(out.contains(u"xmlns=\"http://www.w3.org/2000/svg\""_s));
		QVERIFY(!out.contains(u"<style"_s));
		QVERIFY(!out.contains(u" style=\""_s));
		QVERIFY(!out.contains(u"<!--"_s));

		QString rasterError;
		const QImage img = rasterizeMermaidSvg(res.svg, res.logicalSize, 1.0, {}, &rasterError, DiagramKind::StaticSvg);
		QVERIFY2(!img.isNull(), qPrintable(rasterError));
		QCOMPARE(img.width(), static_cast<int>(std::lround(expectedSize.width())));
		QCOMPARE(img.height(), static_cast<int>(std::lround(expectedSize.height())));

		if(QByteArray(QTest::currentDataTag()) == "sample-cjk-gradient")
		{
			QVERIFY(out.contains(u"viewBox=\"-10 0 360 120\""_s));
			QVERIFY(out.contains(u"fill=\"url(#g)\""_s));
			QVERIFY(out.contains(u"fill=\"#ffffff\""_s));
			QVERIFY(out.contains(u"fill-opacity=\"0.88\""_s));
			QVERIFY(out.contains(u"text-anchor=\"middle\""_s));
			QVERIFY(out.contains(u"font-weight=\"700\""_s));
			// Transparent margin outside the gradient rect, non-transparent gradient inside.
			QCOMPARE(img.pixelColor(2, 2).alpha(), 0);
			const QColor leftGrad = img.pixelColor(30, 20);
			const QColor rightGrad = img.pixelColor(310, 20);
			QVERIFY(leftGrad.alpha() > 200);
			QVERIFY(rightGrad.alpha() > 200);
			QVERIFY(leftGrad != rightGrad);
		}
	}

	void staticSvgStyleCascadeAndRgbaOpacity()
	{
		const QString source = uR"SVG(<svg viewBox="0 0 100 50">
  <defs>
    <style>
      rect { fill: #111111; }
      .box { fill: #222222; }
      rect.box { fill: rgba(255, 255, 255, 0.88); }
    </style>
  </defs>
  <rect class="box" x="0" y="0" width="50" height="50" fill="#000000" fill-opacity="0.5"/>
  <rect class="box" x="50" y="0" width="50" height="50" style="fill: #00ff00"/>
</svg>)SVG"_s;
		const MermaidRenderResult res = prepareSvgPreview(source);
		QVERIFY2(res.ok, qPrintable(res.error));
		const QString out = QString::fromUtf8(res.svg);
		// 0.5 * 0.88 = 0.44 without double multiplication; inline style wins over tag.class.
		QVERIFY(out.contains(u"fill=\"#ffffff\""_s));
		QVERIFY(out.contains(u"fill-opacity=\"0.44\""_s));
		QVERIFY(out.contains(u"fill=\"#00ff00\""_s));
	}

	void staticSvgPathologicalStyleFoldingAndCap()
	{
		// Case 1: 128 duplicate `g` selectors x 1500 duplicate declarations x 2000 `<g/>` nodes.
		// Folding declarations and deduplicating selectors keeps total work small and preserves last-wins semantics.
		QStringList repeatedSelectors;
		repeatedSelectors.reserve(128);
		for(int i = 0; i < 128; ++i)
		{
			repeatedSelectors.append(u"g"_s);
		}
		const QString repeatedDecls = QString(u"fill:red;"_s).repeated(1499) + u"fill:blue;"_s;
		const QString repeatedGroups = QString(u"<g/>"_s).repeated(2000);
		const QString foldedSvg =
			u"<svg viewBox=\"0 0 100 100\"><style>"_s
			+ repeatedSelectors.join(u',')
			+ u"{"_s + repeatedDecls + u"}</style>"_s
			+ repeatedGroups
			+ u"</svg>"_s;

		QElapsedTimer foldedTimer;
		foldedTimer.start();
		const MermaidRenderResult foldedRes = prepareSvgPreview(foldedSvg);
		QVERIFY2(foldedTimer.elapsed() < 2000, "Duplicate CSS folding should finish rapidly without stalling");
		QVERIFY2(foldedRes.ok, qPrintable(foldedRes.error));
		const QString foldedOut = QString::fromUtf8(foldedRes.svg);
		QVERIFY(foldedOut.contains(u"fill=\"#0000ff\""_s));
		QVERIFY(!foldedOut.contains(u"fill=\"#ff0000\""_s));

		// Case 2: Many separate rules exceeding the hard cap on total style property applications (65536).
		// 80 rules * 2 declarations * 500 <g/> = 80000 applications > 65536 -> must fail safely and rapidly.
		const QString separateRules = QString(u"g{fill:red;stroke:blue;}"_s).repeated(80);
		const QString capSvg =
			u"<svg viewBox=\"0 0 100 100\"><style>"_s
			+ separateRules
			+ u"</style>"_s
			+ QString(u"<g/>"_s).repeated(500)
			+ u"</svg>"_s;

		QElapsedTimer capTimer;
		capTimer.start();
		const MermaidRenderResult capRes = prepareSvgPreview(capSvg);
		QVERIFY2(capTimer.elapsed() < 2000, "Style application cap rejection should finish rapidly");
		QVERIFY(!capRes.ok);
		QVERIFY(capRes.svg.isEmpty());
		QCOMPARE(capRes.error, u"SVG preview unavailable"_s);
	}

	void completeSvgStreamingPrefixHandlesProgressiveFrames()
	{
		QVERIFY(!completeSvgStreamingPrefix(u""_s).has_value());
		QVERIFY(!completeSvgStreamingPrefix(u"<div>hi</div>"_s).has_value());
		QVERIFY(!completeSvgStreamingPrefix(u"<!DOCTYPE svg><svg viewBox=\"0 0 10 10\"><rect width=\"5\" height=\"5\"/></svg>"_s).has_value());
		QVERIFY(!completeSvgStreamingPrefix(u"<?xml-stylesheet href=\"x\"?><svg viewBox=\"0 0 10 10\"><rect width=\"5\" height=\"5\"/></svg>"_s).has_value());
		// Unclosed <defs>/<style> or no visible elements yet -> nullopt.
		QVERIFY(!completeSvgStreamingPrefix(u"<svg viewBox=\"0 0 100 50\"><defs><style>.a{fill:#fff}"_s).has_value());
		QVERIFY(!completeSvgStreamingPrefix(u"<svg viewBox=\"0 0 100 50\"><defs><style>.a{fill:#fff}</style></defs>"_s).has_value());
		// Half-tag truncation + nested <g> auto-closing + quoted '>' handling + comment skipping.
		const QString partial = u"<svg viewBox=\"0 0 100 50\"><!-- > --><g><rect x=\"0\" y=\"0\" width=\"40\" height=\"20\" fill=\"#325aaf\"/><text x=\"10\" y=\"35\">a</text><cir"_s;
		const std::optional<QString> completed = completeSvgStreamingPrefix(partial);
		QVERIFY(completed.has_value());
		QVERIFY(completed->endsWith(u"</g></svg>"_s));
		QVERIFY(!completed->contains(u"<cir"_s));
		const MermaidRenderResult preview = prepareSvgPreview(*completed);
		QVERIFY2(preview.ok, qPrintable(preview.error));
		// Disallowed <script> / <image> rejected during streaming.
		QVERIFY(!completeSvgStreamingPrefix(u"<svg viewBox=\"0 0 100 50\"><rect width=\"10\" height=\"10\"/><script>alert(1)</script>"_s).has_value());
		QVERIFY(!completeSvgStreamingPrefix(u"<svg viewBox=\"0 0 100 50\"><rect width=\"10\" height=\"10\"/><image href=\"file:///etc/passwd\"/>"_s).has_value());
	}

	void svgProviderWorksWithoutPele()
	{
		// Must NEVER skip when pele bundle is absent, and must NEVER initialize QJSEngine.
		MermaidService service;
		MermaidImageProvider provider(&service);
		QVERIFY(!service.renderer().isEngineActive());

		const QString svgSource = u"<svg viewBox=\"0 0 120 60\"><rect x=\"4\" y=\"4\" width=\"112\" height=\"52\" fill=\"#325aaf\"/></svg>"_s;
		const QString url1x = service.urlForSvg(svgSource, 1.0);
		const QString url2x = service.urlForSvg(svgSource, 2.0);
		QVERIFY(url1x.startsWith(u"image://mermaid/svg-v1-"_s));
		QVERIFY(MermaidService::isSvgUrl(url1x));
		QCOMPARE(MermaidService::keyForUrl(url1x), MermaidService::keyForUrl(url2x));
		QVERIFY(url1x != service.urlFor(svgSource, themeVariantMap(lightTheme()), 1.0));
		// Oversized input rejected before hashing/registration.
		QVERIFY(service.urlForSvg(QString(MaxSvgSourceBytes + 1, u'x'), 1.0).isEmpty());

		std::unique_ptr<QQuickImageResponse> resp(provider.requestImageResponse(keyFromUrl(url2x), QSize()));
		QVERIFY(resp != nullptr);
		QSignalSpy doneSpy(resp.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(doneSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY2(resp->errorString().isEmpty(), qPrintable(resp->errorString()));
		std::unique_ptr<QQuickTextureFactory> factory(resp->textureFactory());
		QVERIFY(factory != nullptr);
		const QImage img2x = factory->image();
		QCOMPARE(img2x.width(), 240);
		QCOMPARE(img2x.height(), 120);
		QCOMPARE(img2x.devicePixelRatio(), 2.0);
		QVERIFY(!service.renderer().isEngineActive());

		// Cache hit + 4x MermaidSvgDocument vector redraw.
		const auto cached = service.lookupCachedByUrl(url1x);
		QVERIFY(cached.has_value() && cached->ok);
		MermaidSvgDocument doc;
		QVERIFY(doc.load(cached->svg, cached->logicalSize, DiagramKind::StaticSvg));
		QCOMPARE(doc.logicalSize(), QSizeF(120.0, 60.0));
		QImage img4x(480, 240, QImage::Format_ARGB32_Premultiplied);
		img4x.fill(Qt::transparent);
		QPainter p(&img4x);
		doc.render(&p, QRectF(0.0, 0.0, 480.0, 240.0));
		p.end();
		QCOMPARE(img4x.pixelColor(240, 120), QColor(u"#325aaf"_s));
		QCOMPARE(img4x.pixelColor(0, 0).alpha(), 0);

		// Streaming SVG trial: valid prefix succeeds, invalid trial does NOT pollute formal error cache.
		QObject trialOwner;
		QSignalSpy trialSpy(&service, &MermaidService::trialFinished);
		QSignalSpy failSpy(&service, &MermaidService::diagramFailed);
		service.requestSvgTrial(&trialOwner, u"<svg viewBox=\"0 0 80 40\"><rect width=\"40\" height=\"20\" fill=\"#ff0000\"/><cir"_s, 1.0);
		QTRY_COMPARE_WITH_TIMEOUT(trialSpy.count(), 1, AsyncWaitTimeoutMs);
		QCOMPARE(trialSpy.last().at(2).toBool(), true);
		QVERIFY(MermaidService::isSvgUrl(trialSpy.last().at(1).toString()));
		QCOMPARE(failSpy.count(), 0);
		// Trial failure (bad viewBox dimension) does not record formal error or diagramFailed.
		const QString badTrial = u"<svg viewBox=\"0 0 0 0\"><rect width=\"10\" height=\"10\"/>"_s;
		service.requestSvgTrial(&trialOwner, badTrial, 1.0);
		QTRY_COMPARE_WITH_TIMEOUT(trialSpy.count(), 2, AsyncWaitTimeoutMs);
		QCOMPARE(trialSpy.last().at(2).toBool(), false);
		QCOMPARE(failSpy.count(), 0);
		QVERIFY(service.errorFor(trialSpy.last().at(1).toString()).isEmpty());

		// Formal invalid SVG records fixed error and emits diagramFailed.
		const QString badSvgUrl = service.urlForSvg(u"<svg viewBox=\"0 0 10 10\"><script>x</script></svg>"_s, 1.0);
		std::unique_ptr<QQuickImageResponse> badResp(provider.requestImageResponse(keyFromUrl(badSvgUrl), QSize()));
		QSignalSpy badSpy(badResp.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(badSpy.count(), 1, AsyncWaitTimeoutMs);
		QCOMPARE(badResp->errorString(), u"SVG preview unavailable"_s);
		QCOMPARE(service.errorFor(badSvgUrl), u"SVG preview unavailable"_s);
		QCOMPARE(failSpy.count(), 1);
		QVERIFY(!service.renderer().isEngineActive());
	}
};
QTEST_MAIN(TstMermaid)
#include "tst_mermaid.moc"
