// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import QtQuick.Controls.Basic
import RefGui
import org.kde.syntaxhighlighting

// A fenced code card: language label, copy action, highlighted source, and Mermaid/SVG diagram rendering.
Rectangle {
	id: card

	property string content: ""
	property string language: ""
	property bool streaming: false
	property bool fenceClosed: false

	signal imageClicked(var image)

	readonly property string normalizedLanguage: language.trim().toLowerCase()
	readonly property bool isMermaid: normalizedLanguage === "mermaid"
	readonly property bool isSvg: normalizedLanguage === "svg"
	readonly property bool hasDiagramService: typeof Mermaid !== "undefined" && Mermaid !== null
	readonly property bool mermaidAvailable: hasDiagramService && Mermaid.available
	readonly property bool svgEligible: isSvg && fenceClosed && !streaming && hasDiagramService
	readonly property int mermaidTrialInterval: 250
	readonly property int maxSvgDisplayHeight: 640
	property string lastValidDiagramUrl: ""
	property string lastValidMermaidBg: ""
	property string pendingTrialMermaidBg: ""
	property bool showMermaidSource: false
	property string mermaidError: ""
	property string svgError: ""
	property string svgReadyUrl: ""
	property string svgReadyKey: ""
	property var svgDarkOverride: null
	readonly property bool svgUseDarkBackdrop: svgDarkOverride === null ? Theme.dark : Boolean(svgDarkOverride)
	readonly property color svgBackdropColor: svgUseDarkBackdrop ? "#16171a" : "#fafaf9"
	readonly property string svgBackdropName: svgUseDarkBackdrop ? "dark" : "light"
	readonly property color activeDiagramBackground: isSvg
		? svgBackdropColor
		: (streaming && lastValidMermaidBg !== "" ? lastValidMermaidBg : mermaidTheme.bg)
	readonly property var mermaidTheme: ({
		bg: Theme.background.toString(),
		fg: Theme.text.toString(),
		line: Theme.text.toString(),
		accent: (Theme.dark ? Theme.accent : Theme.accentText).toString(),
		muted: Theme.textMuted.toString(),
		surface: Theme.surface.toString(),
		surfaceAlt: Theme.surfaceHover.toString(),
		border: Theme.border.toString(),
		error: Theme.danger.toString(),
		fontFamily: Qt.application.font.family,
		fontFamilyMono: Theme.monoFamily
	})
	readonly property real effectiveDpr: Math.max(1, (Screen.devicePixelRatio || 1) * UiScale.factor)
	readonly property string svgFinalUrl: svgEligible ? Mermaid.urlForSvg(content, effectiveDpr) : ""
	readonly property string effectiveSvgError: svgError !== ""
		? svgError
		: (svgEligible && svgFinalUrl === "" ? qsTr("SVG preview unavailable") : "")
	readonly property string diagramError: isMermaid ? mermaidError : (isSvg ? effectiveSvgError : "")
	readonly property string diagramUrl: isMermaid && mermaidAvailable
		? (streaming ? lastValidDiagramUrl : Mermaid.urlFor(content, mermaidTheme, effectiveDpr))
		: (isSvg && hasDiagramService ? (streaming ? lastValidDiagramUrl : svgFinalUrl) : "")
	readonly property bool showMermaidDiagram: isMermaid && mermaidAvailable && !showMermaidSource && mermaidError === "" && (!streaming || lastValidDiagramUrl !== "")
	readonly property bool shouldLoadSvg: isSvg && hasDiagramService && effectiveSvgError === ""
		&& ((streaming && lastValidDiagramUrl !== "") || (svgEligible && svgFinalUrl !== ""))
	readonly property bool svgCurrentLoaded: svgReadyKey !== "" && diagramUrl !== "" && stripQuery(diagramUrl) === svgReadyKey
	readonly property bool showSvgDiagram: isSvg && hasDiagramService && !showMermaidSource && effectiveSvgError === ""
		&& (streaming ? (lastValidDiagramUrl !== "" && svgReadyKey !== "") : (svgEligible && svgCurrentLoaded))
	readonly property bool showDiagram: showMermaidDiagram || showSvgDiagram
	readonly property bool canToggle: (isMermaid && mermaidAvailable && mermaidError === "" && (!streaming || lastValidDiagramUrl !== ""))
		|| (isSvg && hasDiagramService && effectiveSvgError === "" && (showSvgDiagram || (showMermaidSource && svgReadyKey !== "" && (streaming ? lastValidDiagramUrl !== "" : svgEligible))))
	readonly property real bodyHeight: showDiagram
		? diagramContainer.height
		: (viewport.height + (errorBanner.visible ? errorBanner.height : 0))

	function stripQuery(url) {
		const s = url ? url.toString() : ""
		const q = s.indexOf("?")
		return q >= 0 ? s.slice(0, q) : s
	}

	function syncSvgReadyFromImage() {
		if (!isSvg)
			return
		const currentSource = diagramImage.source.toString()
		if (diagramImage.status === Image.Ready && currentSource !== "" && currentSource === diagramUrl) {
			svgReadyUrl = currentSource
			svgReadyKey = stripQuery(currentSource)
		}
	}

	function resetSvgPreview(preserveBackdrop) {
		svgError = ""
		svgReadyUrl = ""
		svgReadyKey = ""
		if (!preserveBackdrop)
			svgDarkOverride = null
		syncSvgReadyFromImage()
	}

	function syncSource() {
		const next = content
		const current = sourceEdit.text
		if (next === current)
			return
		if (current.length > 0 && next.length > current.length && next.startsWith(current)) {
			sourceEdit.insert(current.length, next.slice(current.length))
			return
		}
		sourceEdit.text = next
	}

	function scheduleMermaidTrial() {
		if (!streaming)
			return
		if ((isMermaid && mermaidAvailable) || (isSvg && hasDiagramService)) {
			if (!mermaidTrialTimer.running)
				mermaidTrialTimer.start()
		}
	}

	Timer {
		id: mermaidTrialTimer
		interval: card.mermaidTrialInterval
		repeat: false
		onTriggered: {
			if (!card.streaming)
				return
			if (card.isMermaid && card.mermaidAvailable) {
				card.pendingTrialMermaidBg = card.mermaidTheme.bg
				Mermaid.requestTrial(card, card.content, card.mermaidTheme, card.effectiveDpr)
			} else if (card.isSvg && card.hasDiagramService) {
				Mermaid.requestSvgTrial(card, card.content, card.effectiveDpr)
			}
		}
	}
	Component.onCompleted: { syncSource(); scheduleMermaidTrial(); syncSvgReadyFromImage() }
	onLanguageChanged: {
		mermaidTrialTimer.stop()
		if (hasDiagramService)
			Mermaid.cancelTrial(card)
		lastValidDiagramUrl = ""
		lastValidMermaidBg = ""
		pendingTrialMermaidBg = ""
		imageActions.cancel(diagramContainer)
		mermaidError = ""
		showMermaidSource = false
		resetSvgPreview(false)
		scheduleMermaidTrial()
	}
	onContentChanged: {
		mermaidError = ""
		if (!streaming)
			resetSvgPreview(false)
		syncSource()
		scheduleMermaidTrial()
	}
	onFenceClosedChanged: {
		if (isSvg && !streaming)
			resetSvgPreview(false)
	}
	onMermaidThemeChanged: {
		if (isMermaid)
			scheduleMermaidTrial()
	}
	onEffectiveDprChanged: {
		if (streaming)
			scheduleMermaidTrial()
	}
	onStreamingChanged: {
		if (!streaming) {
			mermaidTrialTimer.stop()
			if (hasDiagramService)
				Mermaid.cancelTrial(card)
			lastValidDiagramUrl = ""
			lastValidMermaidBg = ""
			pendingTrialMermaidBg = ""
			showMermaidSource = false
			if (isSvg)
				resetSvgPreview(fenceClosed)
		} else {
			scheduleMermaidTrial()
		}
	}
	onDiagramUrlChanged: {
		imageActions.cancel(diagramContainer)
		if (isSvg)
			Qt.callLater(syncSvgReadyFromImage)
	}
	onShowDiagramChanged: if (!showDiagram) imageActions.cancel(diagramContainer)
	onSvgDarkOverrideChanged: imageActions.cancel(diagramContainer)
	Connections {
		target: Theme
		function onDarkChanged() {
			if (card.isMermaid) {
				card.mermaidError = ""
				card.scheduleMermaidTrial()
			}
		}
	}
	Connections {
		target: card.hasDiagramService ? Mermaid : null
		function onTrialFinished(owner, url, ok) {
			if (owner !== card || !ok || !card.streaming)
				return
			const svgUrl = url.startsWith("image://mermaid/svg-v1-")
			if ((card.isMermaid && !svgUrl) || (card.isSvg && svgUrl)) {
				if (card.isMermaid)
					card.lastValidMermaidBg = card.pendingTrialMermaidBg
				card.lastValidDiagramUrl = url
			}
		}
		function onDiagramFailed(url, error) {
			if (!card.isSvg || card.streaming || !card.fenceClosed)
				return
			if (card.svgFinalUrl !== "" && card.stripQuery(url) === card.stripQuery(card.svgFinalUrl)) {
				card.svgReadyUrl = ""
				card.svgReadyKey = ""
				card.svgError = qsTr("SVG preview unavailable")
			}
		}
	}

	implicitHeight: header.height + bodyHeight
	height: implicitHeight
	radius: Theme.radius
	color: Theme.codeBackground
	border.color: Theme.border

	Item {
		id: header
		width: parent.width
		height: 34

		Text {
			textFormat: Text.PlainText
			anchors {
				left: parent.left
				leftMargin: 14
				right: headerActions.left
				rightMargin: 8
				verticalCenter: parent.verticalCenter
			}
			elide: Text.ElideRight
			text: card.language || qsTr("text")
			color: Theme.textMuted
			font.family: Theme.monoFamily
			font.pixelSize: Theme.smallFontSize
		}

		Row {
			id: headerActions
			anchors { right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
			spacing: 4

			TextButton {
				id: svgBackdropButton
				objectName: "svgBackdropButton"
				visible: card.isSvg && card.showSvgDiagram
				text: card.svgUseDarkBackdrop ? qsTr("Light background") : qsTr("Dark background")
				Accessible.name: text
				onClicked: card.svgDarkOverride = !card.svgUseDarkBackdrop
			}

			TextButton {
				id: mermaidToggleButton
				objectName: "diagramToggleButton"
				visible: card.canToggle
				text: card.showMermaidSource ? qsTr("Diagram") : qsTr("Source")
				onClicked: card.showMermaidSource = !card.showMermaidSource
			}

			TextButton {
				id: copyButton
				objectName: "codeCardCopyButton"
				text: copiedFlag.copied ? qsTr("Copied") : qsTr("Copy")
				onClicked: {
					Clipboard.setText(card.content)
					copiedFlag.flash()
				}

				CopiedFlag { id: copiedFlag }
			}
		}
	}

	Item {
		id: diagramContainer
		objectName: "codeCardDiagramContainer"
		y: header.height
		width: parent.width
		height: visible ? Math.max(diagramImage.logicalWidth > 0 ? diagramImage.height + 24 : 64, 0) : 0
		visible: card.showDiagram
		readonly property bool ready: card.isSvg
			? (diagramImage.status === Image.Ready && diagramImage.source.toString() !== "" && diagramImage.source.toString() === card.diagramUrl)
			: (diagramImage.status === Image.Ready)
		readonly property real hoverDim: 0.12
		readonly property int cornerIcon: 20

		Rectangle {
			width: parent.width
			height: 1
			color: Theme.border
		}

		Rectangle {
			objectName: "diagramBackdrop"
			anchors { fill: parent; topMargin: 1; leftMargin: 1; rightMargin: 1; bottomMargin: 1 }
			bottomLeftRadius: Math.max(0, Theme.radius - 1)
			bottomRightRadius: Math.max(0, Theme.radius - 1)
			color: card.isSvg ? card.svgBackdropColor : Theme.background
		}

		Image {
			id: diagramImage
			anchors.centerIn: parent
			readonly property real dpr: card.effectiveDpr
			readonly property real logicalWidth: implicitWidth / dpr
			readonly property real logicalHeight: implicitHeight / dpr
			readonly property real maxDiagramWidth: Math.max(0, card.width - 28)
			readonly property real displayScale: card.isSvg && logicalWidth > 0 && logicalHeight > 0
				? Math.min(1.0, maxDiagramWidth / logicalWidth, card.maxSvgDisplayHeight / logicalHeight)
				: (logicalWidth > 0 ? Math.min(1.0, maxDiagramWidth / logicalWidth) : 0)
			width: logicalWidth > 0 ? logicalWidth * displayScale : 0
			height: logicalHeight > 0 ? logicalHeight * displayScale : 0
			asynchronous: true
			retainWhileLoading: true
			fillMode: Image.PreserveAspectFit
			smooth: width !== logicalWidth || Math.abs((Screen.devicePixelRatio || 1) * UiScale.factor - dpr) > 0.001
			source: card.showMermaidDiagram || card.shouldLoadSvg ? card.diagramUrl : ""
			onStatusChanged: {
				const currentSource = diagramImage.source.toString()
				if (currentSource === "" || currentSource !== card.diagramUrl)
					return
				if (card.isSvg) {
					if (diagramImage.status === Image.Ready) {
						card.svgReadyUrl = currentSource
						card.svgReadyKey = card.stripQuery(currentSource)
					} else if (diagramImage.status === Image.Error && !card.streaming) {
						card.svgReadyUrl = ""
						card.svgReadyKey = ""
						card.svgError = qsTr("SVG preview unavailable")
					}
					return
				}
				if (diagramImage.status === Image.Error && card.mermaidAvailable && !card.streaming) {
					const err = Mermaid.errorFor(currentSource)
					card.mermaidError = err !== "" ? err : qsTr("Failed to render diagram")
				}
			}
		}

		Rectangle {
			anchors { fill: parent; topMargin: 1; leftMargin: 1; rightMargin: 1; bottomMargin: 1 }
			bottomLeftRadius: Math.max(0, Theme.radius - 1)
			bottomRightRadius: Math.max(0, Theme.radius - 1)
			color: Qt.rgba(0, 0, 0, diagramHover.hovered && diagramContainer.ready ? diagramContainer.hoverDim : 0)

			Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

			Rectangle {
				anchors { right: parent.right; bottom: parent.bottom; margins: 8 }
				width: diagramContainer.cornerIcon + 8
				height: diagramContainer.cornerIcon + 8
				radius: Theme.radiusSmall
				color: Qt.rgba(0, 0, 0, 0.52)
				opacity: diagramHover.hovered && diagramContainer.ready ? 1 : 0

				Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }

				Icon {
					anchors.centerIn: parent
					size: diagramContainer.cornerIcon
					name: "maximize"
					color: "white"
				}
			}
		}

		HoverHandler {
			id: diagramHover
			cursorShape: diagramContainer.ready ? Qt.PointingHandCursor : Qt.ArrowCursor
		}
		TapHandler {
			enabled: diagramContainer.ready
			onTapped: {
				let url = card.diagramUrl
				if (card.isSvg && !card.streaming && card.fenceClosed && card.hasDiagramService) {
					const refreshed = Mermaid.urlForSvg(card.content, card.effectiveDpr)
					if (refreshed !== "" && card.stripQuery(refreshed) === card.stripQuery(url))
						url = refreshed
				}
				const payload = {
					sourceUrl: url,
					name: card.language || (card.isSvg ? "svg" : "mermaid"),
					mime: "image/svg+xml",
					size: 0,
					background: card.activeDiagramBackground.toString()
				}
				if (card.isSvg)
					payload.svgBackdrop = card.svgBackdropName
				card.imageClicked(payload)
			}
		}
		TapHandler {
			acceptedButtons: Qt.RightButton
			enabled: card.showDiagram && diagramContainer.ready
				&& diagramImage.source.toString() !== ""
				&& diagramImage.source.toString() === card.diagramUrl
				&& imageActions.available
			onTapped: eventPoint => {
				const capturedUrl = diagramImage.source.toString()
				const capturedBg = card.activeDiagramBackground.toString()
				const capturedName = card.language || (card.isSvg ? "svg" : "mermaid")
				imageActions.openAt(diagramContainer, eventPoint.position, {
					sourceUrl: capturedUrl,
					name: capturedName,
					background: capturedBg
				}, () => card.showDiagram && diagramContainer.ready
					&& diagramImage.source.toString() === capturedUrl)
			}
		}
		ImageActions { id: imageActions }
		Accessible.role: Accessible.Button
		Accessible.name: card.language || (card.isSvg ? "svg" : "mermaid")
	}

	Flickable {
		id: viewport
		objectName: "codeCardViewport"
		y: header.height
		width: card.width
		height: sourceEdit.implicitHeight
		visible: !card.showDiagram
		contentWidth: sourceEdit.width
		contentHeight: height
		flickableDirection: Flickable.HorizontalFlick
		boundsBehavior: Flickable.StopAtBounds
		clip: true
		acceptedButtons: Qt.NoButton
		interactive: contentWidth > width

		ScrollBar.horizontal: ScrollBar {
			id: sideBar
			policy: ScrollBar.AlwaysOn
			visible: size < 1
			contentItem: ScrollHandle {
				implicitHeight: thickness
				pressed: sideBar.pressed
			}
		}

		TextEdit {
			id: sourceEdit
			objectName: "codeCardSource"
			width: Math.max(viewport.width, Math.ceil(sourceEdit.contentWidth) + sourceEdit.leftPadding + sourceEdit.rightPadding)
			leftPadding: 14
			rightPadding: 14
			bottomPadding: 12
			readOnly: true
			selectByMouse: true
			wrapMode: TextEdit.NoWrap
			textFormat: TextEdit.PlainText
			color: Theme.text
			selectionColor: Theme.selection
			selectedTextColor: Theme.text
			font.family: Theme.monoFamily
			font.pixelSize: Theme.codeFontSize
		}
	}

	Item {
		id: errorBanner
		objectName: "codeCardErrorBanner"
		y: header.height + viewport.height
		width: parent.width
		height: visible ? errorText.implicitHeight + 16 : 0
		visible: !card.showDiagram && card.diagramError !== ""

		Rectangle {
			width: parent.width
			height: 1
			color: Theme.border
		}

		Text {
			id: errorText
			objectName: "codeCardErrorText"
			anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; leftMargin: 14; rightMargin: 14 }
			textFormat: Text.PlainText
			wrapMode: Text.Wrap
			color: Theme.dangerText
			font.pixelSize: Theme.smallFontSize
			text: card.isSvg
				? card.diagramError
				: (card.mermaidError === qsTr("Failed to render diagram")
					? card.mermaidError
					: qsTr("Failed to render diagram") + ": " + card.mermaidError)
		}
	}

	// An empty or unknown language resolves to no definition: plain text.
	SyntaxHighlighter {
		textEdit: sourceEdit
		definition: card.language
		theme: Theme.syntaxTheme
	}
}
