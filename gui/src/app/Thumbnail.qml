import QtQuick
import RefGui

// A failed attachment stays clickable: opening the lightbox makes one fresh request.
// When it succeeds the thumbnail can decode from the provider's byte cache.
Item {
	id: thumbnail

	required property string sessionId
	required property var image // {id, mime, size, name}
	property int maxWidth: 160
	property int maxHeight: 96

	property bool exportEnabled: false
	signal clicked()

	readonly property bool ready: picture.status === Image.Ready
	readonly property bool failed: attachment.errorCode !== "" || picture.status === Image.Error
	readonly property string failureText: attachment.errorCode === "attachment_missing" ? qsTr("Image missing")
		: attachment.errorCode === "attachment_damaged" ? qsTr("Image damaged") : qsTr("Image unavailable")
	readonly property real hoverDim: 0.12
	readonly property int cornerIcon: 20
	// image:// URLs without a .svg extension are not treated as scalable by Qt, so sourceSize must include Screen.devicePixelRatio.
	function scaledPx(n) { return Math.max(1, Math.round(n * (Screen.devicePixelRatio || 1) * UiScale.factor)) }

	// Shared with Lightbox. Keep failures on the view, not in the Markdown negative cache.
	// Detach a failed source before Qt delivers the queued error; no automatic retry on resize.
	component AttachmentState: QtObject {
		id: result
		required property string sessionId
		required property string imageId
		required property bool loading
		// The standalone tool-card module has no workspace or ChatSession type.
		readonly property var session: sessionId && imageId && typeof Workspace !== "undefined"
			? Workspace.findSession(sessionId) : null
		function currentCacheGeneration() {
			return typeof Workspace !== "undefined" ? Workspace.snapshotImageCacheGeneration() : 0
		}
		function currentMessageGeneration() {
			return session && imageId ? session.messageImageEpoch(imageId) : 0
		}
		property string errorCode: ""
		property int cacheGeneration: currentCacheGeneration()
		readonly property int sessionGeneration: session ? session.imageGeneration : 0
		property double messageGeneration: currentMessageGeneration()
		property int retryGeneration: 0
		readonly property string cacheTag: cacheGeneration + "-" + sessionGeneration + "-" + messageGeneration + "-" + retryGeneration
		onSessionIdChanged: {
			errorCode = ""
			retryGeneration = 0
			cacheGeneration = currentCacheGeneration()
			messageGeneration = currentMessageGeneration()
		}
		onImageIdChanged: {
			errorCode = ""
			retryGeneration = 0
			cacheGeneration = currentCacheGeneration()
			messageGeneration = currentMessageGeneration()
		}
		onSessionChanged: {
			cacheGeneration = currentCacheGeneration()
			messageGeneration = currentMessageGeneration()
		}
		property Connections results: Connections {
			target: result.session
			function onAttachmentResult(imageId, code) {
				if (imageId !== result.imageId)
					return
				const wasFailed = result.errorCode !== ""
				result.errorCode = code
				if (code === "" && wasFailed)
					result.retryGeneration += 1
			}
			function onMessagesEvicted(ids) {
				// Ordinary IDs end in :part:index; the message itself may contain colons.
				if (ids.indexOf(result.imageId.split(":").slice(0, -2).join(":")) >= 0) {
					result.messageGeneration = result.currentMessageGeneration()
					result.errorCode = "attachment_unavailable"
				}
			}
		}
		property Connections invalidation: Connections {
			target: result.session ? Workspace : null
			function onClearImageCacheRequested() {
				if (result.loading || result.errorCode)
					result.errorCode = "attachment_unavailable"
			}
			function onImageCacheGenerationChanged() {
				if (typeof Workspace === "undefined")
					return
				if (!result.loading && !result.errorCode && Workspace.connectionState === "connected")
					result.cacheGeneration = Workspace.imageCacheGeneration
			}
			function onSessionDropped(session) {
				if (session === result.session)
					result.errorCode = "attachment_unavailable"
			}
		}
	}

	AttachmentState {
		id: attachment
		sessionId: thumbnail.sessionId
		imageId: thumbnail.image.id || ""
		loading: picture.status === Image.Loading
	}

	width: ready ? picture.paintedWidth : maxWidth
	height: ready ? picture.paintedHeight : maxHeight
	clip: true

	Rectangle {
		anchors.fill: parent
		radius: Theme.radiusSmall
		color: Theme.surface
		border.color: Theme.border

		Icon {
			anchors.centerIn: parent
			size: 20
			name: "image"
			color: Theme.textMuted
			visible: !thumbnail.ready && !thumbnail.failed
		}

		Text {
			anchors.centerIn: parent
			width: Math.max(0, parent.width - 8)
			visible: thumbnail.failed
			text: thumbnail.failureText
			textFormat: Text.PlainText
			horizontalAlignment: Text.AlignHCenter
			wrapMode: Text.Wrap
			font.pixelSize: Theme.smallFontSize
			color: Theme.dangerText
		}
	}

	Image {
		id: picture
		anchors.centerIn: parent
		width: thumbnail.maxWidth
		height: thumbnail.maxHeight
		asynchronous: true
		fillMode: Image.PreserveAspectFit
		sourceSize: Qt.size(thumbnail.scaledPx(thumbnail.maxWidth), thumbnail.scaledPx(thumbnail.maxHeight))
		cache: true
		source: attachment.imageId && !attachment.errorCode
			? "image://chatimage/" + attachment.sessionId + "/" + attachment.imageId
			  + "?refresh=" + attachment.cacheTag + "-" + (thumbnail.image.size ?? 0)
			: ""
	}

	// Rounds the corners of the picture and draws its border over it.
	Rectangle {
		anchors.fill: parent
		radius: Theme.radiusSmall
		color: Qt.rgba(0, 0, 0, hover.hovered && thumbnail.ready ? thumbnail.hoverDim : 0)
		border.color: Theme.border

		Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

		Icon {
			anchors { right: parent.right; bottom: parent.bottom; margins: 4 }
			size: thumbnail.cornerIcon
			name: "maximize"
			color: "white"
			opacity: hover.hovered && thumbnail.ready ? 1 : 0

			Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		}
	}

	HoverHandler { id: hover; cursorShape: thumbnail.ready || thumbnail.failed ? Qt.PointingHandCursor : Qt.ArrowCursor }
	TapHandler {
		enabled: thumbnail.ready || thumbnail.failed
		onTapped: thumbnail.clicked()
	}
	TapHandler {
		acceptedButtons: Qt.RightButton
		enabled: thumbnail.exportEnabled && thumbnail.ready && !thumbnail.failed
			&& Boolean(attachment.imageId) && imageActions.available
		onTapped: eventPoint => {
			const capturedSessionId = attachment.sessionId
			const capturedImageId = attachment.imageId
			const capturedName = thumbnail.image && thumbnail.image.name ? String(thumbnail.image.name) : ""
			const capturedCacheGen = attachment.cacheGeneration
			const capturedSessionGen = attachment.sessionGeneration
			const capturedMsgGen = attachment.messageGeneration
			imageActions.openAt(thumbnail, eventPoint.position, {
				sessionId: capturedSessionId,
				id: capturedImageId,
				name: capturedName,
				preview: false,
				cacheGeneration: capturedCacheGen,
				sessionGeneration: capturedSessionGen,
				messageGeneration: capturedMsgGen
			}, () => thumbnail.exportEnabled && thumbnail.ready && !thumbnail.failed
				&& attachment.sessionId === capturedSessionId
				&& attachment.imageId === capturedImageId
				&& attachment.cacheGeneration === capturedCacheGen
				&& attachment.sessionGeneration === capturedSessionGen
				&& attachment.messageGeneration === capturedMsgGen)
		}
	}
	onExportEnabledChanged: if (!exportEnabled) imageActions.cancel(thumbnail)
	onSessionIdChanged: imageActions.cancel(thumbnail)
	onImageChanged: imageActions.cancel(thumbnail)
	ImageActions { id: imageActions }
	Accessible.role: Accessible.Button
	Accessible.name: failed ? failureText : (thumbnail.image.name ?? qsTr("Image"))
	Accessible.onPressAction: if (ready || failed) clicked()
}
