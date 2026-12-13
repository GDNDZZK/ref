pragma ComponentBehavior: Bound
// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import RefGui

// Sun / moon toggle. Rays retract and a "bite" slides over the disc to form the moon.
// Hovering anticipates the next theme:
// - Dark mode (about to switch to light): dawn bursts from behind the lower-left rim as the moon
//   tilts and faint stars drift away.
// - Light mode (about to switch to dark): a lunar eclipse shadow creeps in from the upper-right rim
//   while the sun rays contract inward and dim.
CircleButton {
	id: toggle

	readonly property bool dark: Theme.dark
	property bool holdLightSurface: false
	readonly property bool visualDark: toggle.dark && !toggle.holdLightSurface
	readonly property color glyphColor: toggle.holdLightSurface ? "#1d1d1f" : Theme.text
	property real sunriseProgress: 1.0
	property real sunsetProgress: 1.0
	property bool initialized: false
	readonly property bool sunriseActive: !visualDark && sunriseProgress < 1.0
	readonly property bool sunsetActive: visualDark && sunsetProgress < 1.0
	readonly property bool morphActive: sunriseActive || sunsetActive
	readonly property real sunriseStarFade: 1.0 - smoothstep(0.0, 0.14, sunriseProgress)
	readonly property real biteOut: smoothstep(0.0, 0.24, sunriseProgress)
	readonly property real discShrink: smoothstep(0.20, 0.48, sunriseProgress)
	readonly property real rayEmerge: smoothstep(0.20, 0.48, sunriseProgress)
	readonly property real rayFadeIn: smoothstep(0.18, 0.36, sunriseProgress)
	readonly property real bloomWave: sunriseActive && sunriseProgress > 0.18
		? Math.sin(Math.PI * Math.pow((sunriseProgress - 0.18) / 0.82, 0.62))
		: 0.0
	readonly property real hoverBlend: smoothstep(0.46, 1.0, sunriseProgress)
	readonly property real rotEmerge: smoothstep(0.0, 0.24, sunriseProgress)
	// Light -> Dark (sun -> full disc -> crescent moon + stars)
	readonly property real rayRetract: smoothstep(0.0, 0.30, sunsetProgress)
	readonly property real discExpand: smoothstep(0.0, 0.30, sunsetProgress)
	readonly property real biteIn: smoothstep(0.24, 0.68, sunsetProgress)
	readonly property real sunsetStarIn: smoothstep(0.55, 1.0, sunsetProgress)
	readonly property real sunsetRotT: smoothstep(0.15, 0.75, sunsetProgress)
	readonly property real glyphPixelScale: Math.max(1, (Screen.devicePixelRatio || 1) * UiScale.factor)

	function smoothstep(edge0, edge1, x) {
		const t = Math.max(0, Math.min(1, (x - edge0) / (edge1 - edge0)))
		return t * t * (3 - 2 * t)
	}
	function glyphRgba(c, alpha) {
		const r = Math.round(c.r * 255)
		const g = Math.round(c.g * 255)
		const b = Math.round(c.b * 255)
		const a = Math.max(0, Math.min(1, alpha))
		return "rgba(" + r + "," + g + "," + b + "," + a.toFixed(4) + ")"
	}

	forceLightSurface: toggle.holdLightSurface
	rimColor: toggle.visualDark ? Qt.rgba(0.76, 0.88, 1.0, 1.0) : Qt.rgba(0.16, 0.18, 0.36, 1.0)
	rimCoreColor: toggle.visualDark ? Qt.rgba(0.98, 0.99, 1.0, 1.0) : Qt.rgba(0.06, 0.08, 0.18, 1.0)
	rimBiasAngle: toggle.visualDark ? Math.PI * 0.78 : -Math.PI * 0.25
	rimStrengthScale: toggle.visualDark ? 1.45 : 0.45
	eclipseShade: toggle.visualDark ? 0.0 : 1.35 * toggle.hoverBlend

	Accessible.name: toggle.dark ? qsTr("Switch to light theme") : qsTr("Switch to dark theme")

	Component.onCompleted: initialized = true

	NumberAnimation {
		id: sunriseAnim
		target: toggle
		property: "sunriseProgress"
		from: 0.0
		to: 1.0
		duration: 580
		easing.type: Easing.Linear
	}
	NumberAnimation {
		id: sunsetAnim
		target: toggle
		property: "sunsetProgress"
		from: 0.0
		to: 1.0
		duration: 540
		easing.type: Easing.Linear
	}

	onVisualDarkChanged: {
		if (!initialized)
			return
		if (!visualDark) {
			sunsetAnim.stop()
			sunsetProgress = 1.0
			sunriseProgress = 0.0
			sunriseAnim.restart()
		} else {
			sunriseAnim.stop()
			sunriseProgress = 1.0
			sunsetProgress = 0.0
			sunsetAnim.restart()
		}
	}

	Item {
		id: glyph
		anchors.centerIn: parent
		width: 16
		height: 16
		readonly property real pad: 4
		readonly property real lightRot: (toggle.hovered ? -22 * toggle.hoverBlend : 0) + 18 * toggle.bloomWave
		readonly property real lightScale: 1.0 + (toggle.hovered ? -0.04 * toggle.hoverBlend : 0)
		readonly property real lightRayY: -1.0 + (toggle.hovered ? 2.5 * toggle.hoverBlend : 0.0) - 1.8 * toggle.bloomWave
		readonly property real lightRayOpacity: 1.0 - (toggle.hovered ? 0.48 * toggle.hoverBlend : 0.0)
		readonly property real sunsetStartY: toggle.hovered ? 1.5 : -1.0
		readonly property real sunsetStartOp: toggle.hovered ? 0.52 : 1.0

		property real glyphRot: toggle.sunsetActive
			? (toggle.hovered ? -22 : 0) * (1 - toggle.sunsetRotT) + (toggle.hovered ? -12 : 0) * toggle.sunsetRotT
			: (toggle.visualDark
				? (toggle.hovered ? -12 : 0)
				: (toggle.sunriseActive
					? (toggle.hovered ? -12 : 0) * (1 - toggle.rotEmerge) + lightRot * toggle.rotEmerge
					: lightRot))
		property real glyphScale: toggle.sunsetActive
			? (toggle.hovered ? 0.96 : 1.0) * (1 - toggle.sunsetRotT) + (toggle.hovered ? 1.08 : 1.0) * toggle.sunsetRotT
			: (toggle.visualDark
				? (toggle.hovered ? 1.08 : 1.0)
				: (toggle.sunriseActive
					? (toggle.hovered ? 1.08 : 1.0) * (1 - toggle.rotEmerge) + lightScale * toggle.rotEmerge
					: lightScale))
		property color strokeColor: toggle.glyphColor
		property real rayY: toggle.sunsetActive
			? sunsetStartY + (6.0 - sunsetStartY) * toggle.rayRetract
			: (toggle.visualDark ? 6.0 : 6.0 + (lightRayY - 6.0) * toggle.rayEmerge)
		property real rayOpacity: toggle.sunsetActive
			? sunsetStartOp * (1.0 - toggle.rayRetract)
			: (toggle.visualDark ? 0.0 : lightRayOpacity * toggle.rayFadeIn)
		readonly property real discSize: toggle.sunriseActive
			? 14.0 - 6.0 * toggle.discShrink
			: (toggle.sunsetActive
				? 8.0 + 6.0 * toggle.discExpand
				: (toggle.visualDark ? 14.0 : 8.0))
		readonly property real biteX: toggle.sunriseActive
			? 6.0 + 7.0 * toggle.biteOut
			: (toggle.sunsetActive
				? 13.0 - 7.0 * toggle.biteIn
				: (toggle.visualDark ? 6.0 : 13.0))
		readonly property real biteY: toggle.sunriseActive
			? -2.0 - 7.0 * toggle.biteOut
			: (toggle.sunsetActive
				? -9.0 + 7.0 * toggle.biteIn
				: (toggle.visualDark ? -2.0 : -9.0))
		readonly property real biteScale: toggle.sunriseActive
			? 1.0 - toggle.biteOut
			: (toggle.sunsetActive
				? toggle.biteIn
				: (toggle.visualDark ? 1.0 : 0.0))
		property real star1X: toggle.visualDark && toggle.hovered ? 12.2 : 10.6
		property real star1Y: toggle.visualDark && toggle.hovered ? 0.8 : 2.2
		property real star1Scale: toggle.sunriseActive
			? (toggle.hovered ? toggle.sunriseStarFade : 0.0)
			: (toggle.sunsetActive
				? (toggle.hovered ? toggle.sunsetStarIn : 0.0)
				: (toggle.visualDark && toggle.hovered ? 1.0 : 0.0))
		property real star1Opacity: toggle.sunriseActive
			? (toggle.hovered ? 0.88 * toggle.sunriseStarFade : 0.0)
			: (toggle.sunsetActive
				? (toggle.hovered ? 0.88 * toggle.sunsetStarIn : 0.0)
				: (toggle.visualDark && toggle.hovered ? 0.88 : 0.0))
		property real star2X: toggle.visualDark && toggle.hovered ? 14.5 : 13.0
		property real star2Y: toggle.visualDark && toggle.hovered ? 4.8 : 6.0
		property real star2Scale: toggle.sunriseActive
			? (toggle.hovered ? toggle.sunriseStarFade : 0.0)
			: (toggle.sunsetActive
				? (toggle.hovered ? toggle.sunsetStarIn : 0.0)
				: (toggle.visualDark && toggle.hovered ? 1.0 : 0.0))
		property real star2Opacity: toggle.sunriseActive
			? (toggle.hovered ? 0.68 * toggle.sunriseStarFade : 0.0)
			: (toggle.sunsetActive
				? (toggle.hovered ? 0.68 * toggle.sunsetStarIn : 0.0)
				: (toggle.visualDark && toggle.hovered ? 0.68 : 0.0))

		Behavior on glyphRot {
			enabled: !toggle.morphActive
			SpringAnimation { spring: 4.5; damping: 0.28; epsilon: 0.05 }
		}
		Behavior on glyphScale {
			enabled: !toggle.morphActive
			SpringAnimation { spring: 4.8; damping: 0.30; epsilon: 0.002 }
		}
		Behavior on strokeColor { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		Behavior on rayY {
			enabled: !toggle.morphActive
			SpringAnimation { spring: 4.6; damping: 0.32; epsilon: 0.05 }
		}
		Behavior on rayOpacity {
			enabled: !toggle.morphActive
			NumberAnimation { duration: Motion.standard; easing.type: Motion.ease }
		}
		Behavior on star1X { SpringAnimation { spring: 4.6; damping: 0.28; epsilon: 0.05 } }
		Behavior on star1Y { SpringAnimation { spring: 4.6; damping: 0.28; epsilon: 0.05 } }
		Behavior on star1Scale { enabled: !toggle.morphActive; NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
		Behavior on star1Opacity { enabled: !toggle.morphActive; NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
		Behavior on star2X { SpringAnimation { spring: 3.6; damping: 0.30; epsilon: 0.05 } }
		Behavior on star2Y { SpringAnimation { spring: 3.6; damping: 0.30; epsilon: 0.05 } }
		Behavior on star2Scale { enabled: !toggle.morphActive; NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
		Behavior on star2Opacity { enabled: !toggle.morphActive; NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

		onGlyphRotChanged: glyphCanvas.requestPaint()
		onGlyphScaleChanged: glyphCanvas.requestPaint()
		onStrokeColorChanged: glyphCanvas.requestPaint()
		onRayYChanged: glyphCanvas.requestPaint()
		onRayOpacityChanged: glyphCanvas.requestPaint()
		onDiscSizeChanged: glyphCanvas.requestPaint()
		onBiteXChanged: glyphCanvas.requestPaint()
		onBiteYChanged: glyphCanvas.requestPaint()
		onBiteScaleChanged: glyphCanvas.requestPaint()
		onStar1XChanged: glyphCanvas.requestPaint()
		onStar1YChanged: glyphCanvas.requestPaint()
		onStar1ScaleChanged: glyphCanvas.requestPaint()
		onStar1OpacityChanged: glyphCanvas.requestPaint()
		onStar2XChanged: glyphCanvas.requestPaint()
		onStar2YChanged: glyphCanvas.requestPaint()
		onStar2ScaleChanged: glyphCanvas.requestPaint()
		onStar2OpacityChanged: glyphCanvas.requestPaint()

		Connections {
			target: toggle
			function onGlyphPixelScaleChanged() { glyphCanvas.requestPaint() }
		}

		Canvas {
			id: glyphCanvas
			x: -glyph.pad
			y: -glyph.pad
			readonly property real logicalW: glyph.width + 2 * glyph.pad
			readonly property real logicalH: glyph.height + 2 * glyph.pad
			width: Math.max(1, Math.ceil(logicalW * toggle.glyphPixelScale))
			height: Math.max(1, Math.ceil(logicalH * toggle.glyphPixelScale))
			transformOrigin: Item.TopLeft
			scale: 1 / toggle.glyphPixelScale
			renderTarget: Canvas.Image

			onWidthChanged: requestPaint()
			onHeightChanged: requestPaint()
			Component.onCompleted: requestPaint()

			function drawStar(ctx, x, y, size, radius, sc, op) {
				if (sc <= 0.005 || op <= 0.005)
					return
				const half = size * 0.5
				const rr = Math.min(radius, half)
				ctx.save()
				ctx.translate(x + half, y + half)
				ctx.rotate(Math.PI * 0.25)
				ctx.scale(sc, sc)
				ctx.fillStyle = toggle.glyphRgba(glyph.strokeColor, op)
				ctx.beginPath()
				ctx.moveTo(-half + rr, -half)
				ctx.lineTo(half - rr, -half)
				ctx.arcTo(half, -half, half, -half + rr, rr)
				ctx.lineTo(half, half - rr)
				ctx.arcTo(half, half, half - rr, half, rr)
				ctx.lineTo(-half + rr, half)
				ctx.arcTo(-half, half, -half, half - rr, rr)
				ctx.lineTo(-half, -half + rr)
				ctx.arcTo(-half, -half, -half + rr, -half, rr)
				ctx.closePath()
				ctx.fill()
				ctx.restore()
			}

			onPaint: {
				const ctx = getContext("2d")
				if (!ctx || glyph.width <= 0 || glyph.height <= 0)
					return
				ctx.setTransform(1, 0, 0, 1, 0, 0)
				ctx.clearRect(0, 0, width, height)
				const ps = toggle.glyphPixelScale
				ctx.setTransform(ps, 0, 0, ps, 0, 0)
				ctx.translate(glyph.pad + 8.0, glyph.pad + 8.0)
				ctx.rotate(glyph.glyphRot * Math.PI / 180.0)
				ctx.scale(glyph.glyphScale, glyph.glyphScale)
				ctx.translate(-8.0, -8.0)

				// 1. Center sun/moon disc.
				ctx.globalCompositeOperation = "source-over"
				ctx.fillStyle = toggle.glyphRgba(glyph.strokeColor, 1.0)
				ctx.beginPath()
				ctx.arc(8.0, 8.0, glyph.discSize * 0.5, 0, Math.PI * 2)
				ctx.fill()

				// 2. Crisp crescent cutout via destination-out.
				if (glyph.biteScale > 0.002) {
					ctx.globalCompositeOperation = "destination-out"
					ctx.fillStyle = "#000000"
					ctx.beginPath()
					ctx.arc(glyph.biteX + 5.5, glyph.biteY + 5.5, 5.5 * glyph.biteScale, 0, Math.PI * 2)
					ctx.fill()
				}

				// 3. Sun rays + dawn-drifting star glints.
				ctx.globalCompositeOperation = "source-over"
				if (glyph.rayOpacity > 0.005) {
					ctx.strokeStyle = toggle.glyphRgba(glyph.strokeColor, glyph.rayOpacity)
					ctx.lineWidth = 2.0
					ctx.lineCap = "round"
					for (let i = 0; i < 8; ++i) {
						ctx.save()
						ctx.translate(8.0, 8.0)
						ctx.rotate(i * Math.PI * 0.25)
						ctx.translate(-8.0, -8.0)
						ctx.beginPath()
						ctx.moveTo(8.0, glyph.rayY + 1.0)
						ctx.lineTo(8.0, glyph.rayY + 3.0)
						ctx.stroke()
						ctx.restore()
					}
				}

				drawStar(ctx, glyph.star1X, glyph.star1Y, 2.8, 0.6, glyph.star1Scale, glyph.star1Opacity)
				drawStar(ctx, glyph.star2X, glyph.star2Y, 2.0, 0.5, glyph.star2Scale, glyph.star2Opacity)
			}
		}
	}
}
