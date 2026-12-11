#include "math/math_image_provider.h"
#include "math/math_renderer.h"

#include <QImage>
#include <QQuickTextureFactory>
#include <QSignalSpy>
#include <QSizeF>
#include <QStringList>
#include <QtTest>

#include <memory>

using namespace Qt::StringLiterals;
using namespace refgui::math;

namespace
{

constexpr int IdleReclaimTimeoutMs = 80;
constexpr int LongIdleTimeoutMs = 5000;
constexpr int AsyncWaitTimeoutMs = 5000;
constexpr int MaxRasterDim = 4096;

QString keyFromUrl(const QString& url)
{
	const QString prefix = u"image://math/"_s;
	return url.startsWith(prefix) ? url.sliced(prefix.size()) : url;
}

} // namespace

class TstMath : public QObject
{
	Q_OBJECT

private slots:
	void postProcessSvgReplacesCurrentColorAndComputesSizes()
	{
		const QString raw =
			u"<svg style=\"vertical-align: -0.5ex; color: currentColor\" "
			"width=\"4.5ex\" height=\"3ex\" role=\"img\" focusable=\"false\" "
			"viewBox=\"0 -1000 2000 1500\">"
			"<g stroke=\"currentColor\" fill=\"currentColor\">"
			"<rect x=\"0\" y=\"-1000\" width=\"2000\" height=\"1500\"/>"
			"</g></svg>"_s;

		QSizeF logicalSize;
		const QByteArray bytes = postProcessMathSvg(raw, u"#e6e6e9"_s, 16.0, &logicalSize);
		const QString out = QString::fromUtf8(bytes);

		QCOMPARE(logicalSize, QSizeF(32.0, 24.0));
		QVERIFY(!out.contains(u"currentColor"_s, Qt::CaseInsensitive));
		QVERIFY(out.contains(u"#e6e6e9"_s));
		QVERIFY(out.contains(u"xmlns=\"http://www.w3.org/2000/svg\""_s));
		QVERIFY(out.contains(u"xmlns:xlink=\"http://www.w3.org/1999/xlink\""_s));
		QVERIFY(out.contains(u"width=\"32px\""_s));
		QVERIFY(out.contains(u"height=\"24px\""_s));
		QVERIFY(!out.contains(u"role="_s));
		QVERIFY(!out.contains(u"focusable="_s));
		QVERIFY(!out.contains(u"vertical-align"_s));

		const QString asymmetricRaw = u"<svg viewBox=\"0 -800 1000 800\"><path d=\"M0 0\"/></svg>"_s;
		QSizeF inlineSize;
		const QString inlineOut = QString::fromUtf8(postProcessMathSvg(asymmetricRaw, u"#1d1d1f"_s, 16.0, &inlineSize, true));
		QVERIFY(qFuzzyCompare(inlineSize.width(), 16.0));
		QVERIFY(qFuzzyCompare(inlineSize.height(), 17.6));
		QVERIFY(inlineOut.contains(u"viewBox=\"0 -800 1000 1100\""_s));
		QVERIFY(inlineOut.contains(u"height=\"17.6px\""_s));
	}

	void rasterizeSvgProducesDprImageAndBoundsDimensions()
	{
		const QByteArray svg = QByteArrayLiteral(
			"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40px\" height=\"20px\" viewBox=\"0 0 40 20\">"
			"<rect x=\"0\" y=\"0\" width=\"40\" height=\"20\" fill=\"#356889\"/>"
			"</svg>");

		QString err;
		const QImage img2x = rasterizeMathSvg(svg, QSizeF(40.0, 20.0), 2.0, {}, &err);
		QVERIFY2(!img2x.isNull(), qPrintable(err));
		QCOMPARE(img2x.size(), QSize(80, 40));
		QCOMPARE(img2x.devicePixelRatio(), 2.0);

		const QImage bounded = rasterizeMathSvg(svg, QSizeF(40.0, 20.0), 2.0, QSize(10000, 5000), &err);
		QVERIFY(!bounded.isNull());
		QVERIFY(bounded.width() <= MaxRasterDim);
		QVERIFY(bounded.height() <= MaxRasterDim);

		QString badErr;
		const QImage invalid = rasterizeMathSvg(QByteArrayLiteral("not svg"), QSizeF(10.0, 10.0), 1.0, {}, &badErr);
		QVERIFY(invalid.isNull());
		QVERIFY(!badErr.isEmpty());
	}

	void rendersComplexFormulasAndMatrices()
	{
		MathRenderer renderer;
		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
			         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
			QSKIP("Math bundle mathjax-svg.global.js is not embedded");
		}

		const QStringList formulas = {
			u"\\sum_{k=0}^{63} 2^k = 2^{64} - 1"_s,
			u"\\frac{10^{303}}{10^{100}}"_s,
			u"\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}"_s,
		};
		for(const QString& tex : formulas)
		{
			const MathRenderResult res = renderer.renderSync(tex, u"#1d1d1f"_s, 16.0, true);
			QVERIFY2(res.ok, qPrintable(res.error));
			QVERIFY(res.logicalSize.width() > 0.0);
			QVERIFY(res.logicalSize.height() > 0.0);
			const QString svgText = QString::fromUtf8(res.svg);
			QVERIFY(svgText.contains(u"<svg"_s));
			QVERIFY(!svgText.contains(u"currentColor"_s, Qt::CaseInsensitive));
			QVERIFY(svgText.contains(u"#1d1d1f"_s));

			const QImage img = rasterizeMathSvg(res.svg, res.logicalSize, 2.0, {});
			QVERIFY(!img.isNull());
			QVERIFY(img.width() > 0);
			QVERIFY(img.height() > 0);
			QCOMPARE(img.devicePixelRatio(), 2.0);
		}
	}

	void returnsErrorOnInvalidTex()
	{
		MathRenderer renderer;
		const MathRenderResult emptyRes = renderer.renderSync(u"   \n  "_s, u"#1d1d1f"_s, 16.0, true);
		QVERIFY(!emptyRes.ok);
		QVERIFY(!emptyRes.error.isEmpty());

		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
			         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
			QSKIP("Math bundle mathjax-svg.global.js is not embedded");
		}

		const MathRenderResult invalidRes = renderer.renderSync(u"\\frac{1"_s, u"#1d1d1f"_s, 16.0, true);
		QVERIFY(!invalidRes.ok);
		QVERIFY(!invalidRes.error.isEmpty());
	}

	void lazyInitAndIdleReclamation()
	{
		MathRenderer renderer;
		if(!renderer.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
			         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
			QSKIP("Math bundle mathjax-svg.global.js is not embedded");
		}
		QVERIFY(!renderer.isEngineActive());
		renderer.setIdleTimeoutMs(LongIdleTimeoutMs);

		const MathRenderResult first = renderer.renderSync(u"E = mc^2"_s, u"#1d1d1f"_s, 16.0, true);
		QVERIFY2(first.ok, qPrintable(first.error));
		QVERIFY(renderer.isEngineActive());

		renderer.setIdleTimeoutMs(IdleReclaimTimeoutMs);
		QTRY_VERIFY_WITH_TIMEOUT(!renderer.isEngineActive(), AsyncWaitTimeoutMs);

		const MathRenderResult second = renderer.renderSync(u"a^2 + b^2 = c^2"_s, u"#1d1d1f"_s, 16.0, true);
		QVERIFY2(second.ok, qPrintable(second.error));
		QVERIFY(renderer.isEngineActive());
		QVERIFY(second.svg.contains("<svg"));

		QTRY_VERIFY_WITH_TIMEOUT(!renderer.isEngineActive(), AsyncWaitTimeoutMs);
	}

	void imageProviderCachesAndServesValidImage()
	{
		QCOMPARE(MathService::keyForUrl(u"image://math/abc123"_s), u"abc123"_s);
		QVERIFY(MathService::keyForUrl(u"image://math/"_s).isEmpty());
		QVERIFY(MathService::keyForUrl(u"image://mermaid/abc"_s).isEmpty());

		MathService service;
		if(!service.isAvailable())
		{
			QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
			         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
			QSKIP("Math bundle mathjax-svg.global.js is not embedded");
		}

		MathImageProvider provider(&service);
		const QString url = service.urlFor(u"\\int_0^\\infty e^{-x^2} dx = \\frac{\\sqrt{\\pi}}{2}"_s, u"#1d1d1f"_s, 16.0);
		QVERIFY(url.startsWith(u"image://math/"_s));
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

		const std::optional<MathService::CachedEntry> cached = service.lookupCachedByUrl(url);
		QVERIFY(cached.has_value());
		QVERIFY(cached->ok);

		std::unique_ptr<QQuickImageResponse> second(provider.requestImageResponse(id, QSize()));
		QVERIFY(second != nullptr);
		QSignalSpy secondSpy(second.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(secondSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY2(second->errorString().isEmpty(), qPrintable(second->errorString()));
		std::unique_ptr<QQuickTextureFactory> secondTex(second->textureFactory());
		QVERIFY(secondTex != nullptr);
		QVERIFY(!secondTex->image().isNull());

		QSignalSpy failedSpy(&service, &MathService::formulaFailed);
		const QString badUrl = service.urlFor(u"\\frac{1"_s, u"#1d1d1f"_s, 16.0);
		std::unique_ptr<QQuickImageResponse> badResp(provider.requestImageResponse(keyFromUrl(badUrl), QSize()));
		QSignalSpy badSpy(badResp.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(badSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY(!badResp->errorString().isEmpty());
		QVERIFY(!service.errorFor(badUrl).isEmpty());
		QCOMPARE(failedSpy.count(), 1);

		const QString cancelUrl = service.urlFor(u"x^3 + y^3 = z^3"_s, u"#1d1d1f"_s, 16.0);
		std::unique_ptr<QQuickImageResponse> cancelled(provider.requestImageResponse(keyFromUrl(cancelUrl), QSize()));
		QSignalSpy cancelSpy(cancelled.get(), &QQuickImageResponse::finished);
		cancelled->cancel();
		QCOMPARE(cancelSpy.count(), 1);
		QCOMPARE(cancelled->errorString(), u"cancelled"_s);
		QTest::qWait(50);
		const QString blockUrl = service.urlFor(u"x^2"_s, u"#1d1d1f"_s, 16.0, true);
		const QString inlineUrl = service.urlFor(u"x^2"_s, u"#1d1d1f"_s, 16.0, false);
		QVERIFY(blockUrl != inlineUrl);
		const QString inlineKey = service.keyFor(u"x^2"_s, u"#1d1d1f"_s, 16.0, false);
		QCOMPARE(MathService::keyForUrl(inlineUrl), inlineKey);

		const QString scaledUrl = service.urlFor(u"x^2"_s, u"#1d1d1f"_s, 16.0, true, 2.5);
		QVERIFY(scaledUrl.contains(u"?dpr=2.500"_s));
		QCOMPARE(MathService::keyForUrl(scaledUrl), MathService::keyForUrl(blockUrl));
		std::unique_ptr<QQuickImageResponse> scaledResp(provider.requestImageResponse(keyFromUrl(scaledUrl), QSize()));
		QVERIFY(scaledResp != nullptr);
		QSignalSpy scaledSpy(scaledResp.get(), &QQuickImageResponse::finished);
		QTRY_COMPARE_WITH_TIMEOUT(scaledSpy.count(), 1, AsyncWaitTimeoutMs);
		QVERIFY2(scaledResp->errorString().isEmpty(), qPrintable(scaledResp->errorString()));
		std::unique_ptr<QQuickTextureFactory> scaledTex(scaledResp->textureFactory());
		QVERIFY(scaledTex != nullptr);
		QCOMPARE(scaledTex->image().devicePixelRatio(), 2.5);
	}
};

QTEST_MAIN(TstMath)
#include "tst_math.moc"
