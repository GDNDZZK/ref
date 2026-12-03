#include "mermaid/mermaid_image_provider.h"
#include "mermaid/mermaid_renderer.h"

#include <QImage>
#include <QQuickTextureFactory>
#include <QSignalSpy>
#include <QtTest>

#include <memory>

using namespace Qt::StringLiterals;
using namespace refgui::mermaid;

namespace
{

constexpr int IdleReclaimTimeoutMs = 80;
constexpr int LongIdleTimeoutMs = 5000;
constexpr int AsyncWaitTimeoutMs = 5000;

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
		const QString backdrop = u"<rect width=\"100%\" height=\"100%\" fill=\"%1\" />"_s.arg(theme.bg);
		QCOMPARE(out.count(backdrop), 1);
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
};

QTEST_MAIN(TstMermaid)
#include "tst_mermaid.moc"
