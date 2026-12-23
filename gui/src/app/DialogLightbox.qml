pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// Full-size image/Mermaid viewer layered over a dialog's FocusScope root.
// Reparents itself to `hostDialog` to escape scrollable bodies, swallows clicks
// so the dialog's backdrop TapHandler does not dismiss it, and restores focus on close.
Item {
	id: root

	required property Item hostDialog
	property string sessionId: ""

	readonly property bool shown: lightboxLoader.item ? (lightboxLoader.item as Lightbox).shown : false

	property string pendingSessionId: ""
	property var pendingImage: null

	function open(image, session) {
		if (!image)
			return
		pendingSessionId = session !== undefined ? String(session ?? "") : sessionId
		pendingImage = image
		if (lightboxLoader.item) {
			(lightboxLoader.item as Lightbox).open(pendingSessionId, image, [image])
		} else {
			lightboxLoader.active = true
		}
	}

	function close() {
		if (lightboxLoader.item)
			(lightboxLoader.item as Lightbox).close()
	}

	parent: hostDialog
	anchors.fill: parent
	z: 100
	visible: lightboxLoader.item ? ((lightboxLoader.item as Lightbox).shown || (lightboxLoader.item as Lightbox).opacity > 0) : false

	// Swallows clicks so the dialog's backdrop TapHandler only sees taps when the lightbox is closed.
	TapHandler {
		gesturePolicy: TapHandler.ReleaseWithinBounds
	}

	Loader {
		id: lightboxLoader
		anchors.fill: parent
		active: false
		sourceComponent: Lightbox {}
		onLoaded: {
			if (root.pendingImage)
				(item as Lightbox).open(root.pendingSessionId, root.pendingImage, [root.pendingImage])
		}
		Connections {
			target: lightboxLoader.item
			function onClosed() {
				root.pendingImage = null
				if (lightboxLoader.item)
					(lightboxLoader.item as Lightbox).focus = false
				lightboxLoader.focus = false
				root.focus = false
				if (root.hostDialog)
					root.hostDialog.forceActiveFocus()
				if (lightboxLoader.item && !(lightboxLoader.item as Lightbox).shown && (lightboxLoader.item as Lightbox).opacity <= 0)
					lightboxLoader.active = false
			}
			function onOpacityChanged() {
				if (lightboxLoader.item && !(lightboxLoader.item as Lightbox).shown && (lightboxLoader.item as Lightbox).opacity <= 0) {
					root.pendingImage = null
					lightboxLoader.active = false
				}
			}
		}
	}
}
