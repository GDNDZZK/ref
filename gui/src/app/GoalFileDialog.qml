pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// Modal preview for a goal file recorded on a successful create_session / resume_session call.
ModalDialog {
	id: dialog
	objectName: "goalFileDialog"

	readonly property string sessionId: String(Workspace.dialogArgs.sessionId ?? "")
	readonly property string messageId: String(Workspace.dialogArgs.messageId ?? "")
	readonly property string callId: String(Workspace.dialogArgs.callId ?? "")
	readonly property string path: String(Workspace.dialogArgs.path ?? "")
	readonly property string fileName: Format.dirName(dialog.path)
	readonly property string extension: {
		const dot = dialog.fileName.lastIndexOf(".")
		return dot > 0 && dot < dialog.fileName.length - 1 ? dialog.fileName.slice(dot + 1).toLowerCase() : ""
	}
	readonly property bool isMarkdown: extension === "md" || extension === "markdown"

	readonly property string phaseLoading: "loading"
	readonly property string phaseReady: "ready"
	readonly property string phaseError: "error"

	property string phase: phaseLoading
	property string errorText: ""
	property var file: null
	property int loadAttempt: 0

	readonly property bool isTextReady: phase === phaseReady && Boolean(file) && file.kind === "text"
	readonly property bool isImageReady: phase === phaseReady && Boolean(file) && file.kind === "image"
	readonly property var segments: {
		if (!dialog.isTextReady)
			return []
		const text = String(dialog.file.text ?? "")
		if (dialog.isMarkdown)
			return Workspace.parseRichContent(text)
		return [{ kind: "code", content: text, language: dialog.extension }]
	}

	function load() {
		const attempt = ++dialog.loadAttempt
		dialog.phase = dialog.phaseLoading
		dialog.errorText = ""
		dialog.file = null
		imageActions.cancel(goalFileImage)
		Workspace.fetchGoalFile(dialog.sessionId, dialog.messageId, dialog.callId, dialog.path, dialog.replyWhileOpen((ok, payload) => {
			if (attempt !== dialog.loadAttempt)
				return
			if (ok) {
				dialog.file = payload
				dialog.phase = dialog.phaseReady
			} else {
				dialog.errorText = String(payload ?? "")
				dialog.phase = dialog.phaseError
			}
		}))
	}

	function openLightbox(image) {
		dialogLightbox.open(image, dialog.sessionId)
	}

	function openImageLightbox() {
		if (!dialog.isImageReady)
			return
		dialog.openLightbox({
			sourceUrl: String(dialog.file.sourceUrl ?? ""),
			name: dialog.fileName,
			mime: String(dialog.file.mime ?? ""),
			size: Number(dialog.file.bytes ?? 0)
		})
	}

	dialogWidth: Theme.dialogWidthWide
	title: dialog.fileName

	Component.onCompleted: load()
	onVisibleChanged: if (!visible) imageActions.cancel(goalFileImage)

	Column {
		id: contentColumn
		x: Theme.dialogPadding
		width: parent ? Math.max(0, parent.width - 2 * Theme.dialogPadding) : 0
		bottomPadding: Theme.dialogPadding
		spacing: 10

		ProseText {
			objectName: "goalFilePath"
			width: contentColumn.width
			textFormat: TextEdit.PlainText
			text: dialog.path
			color: Theme.textMuted
			font.family: Theme.monoFamily
			font.pixelSize: Theme.smallFontSize
		}

		Text {
			objectName: "goalFileCaption"
			visible: dialog.phase === dialog.phaseReady && Boolean(dialog.file)
			textFormat: Text.PlainText
			width: contentColumn.width
			text: visible ? qsTr("%1 · Current content on disk").arg(Format.bytes(dialog.file.bytes)) : ""
			color: Theme.textMuted
			font.pixelSize: Theme.smallFontSize
			wrapMode: Text.Wrap
		}

		Text {
			objectName: "goalFileLoading"
			visible: dialog.phase === dialog.phaseLoading
			textFormat: Text.PlainText
			width: contentColumn.width
			topPadding: 16
			bottomPadding: 16
			horizontalAlignment: Text.AlignHCenter
			text: qsTr("Loading file…")
			color: Theme.textMuted
			font.pixelSize: Theme.secondaryFontSize
		}

		Rectangle {
			objectName: "goalFileError"
			visible: dialog.phase === dialog.phaseError
			width: contentColumn.width
			height: visible ? errorColumn.implicitHeight + 24 : 0
			radius: Theme.radiusSmall
			color: Theme.warningSurface
			border.color: Theme.warningBorder

			Column {
				id: errorColumn
				x: 12
				y: 12
				width: Math.max(0, parent.width - 24)
				spacing: 4

				Text {
					textFormat: Text.PlainText
					width: parent.width
					text: qsTr("Cannot preview this file")
					color: Theme.warningText
					font.pixelSize: Theme.secondaryFontSize
					font.bold: true
					wrapMode: Text.Wrap
				}
				Text {
					objectName: "goalFileErrorText"
					textFormat: Text.PlainText
					width: parent.width
					text: dialog.errorText
					color: Theme.text
					font.pixelSize: Theme.smallFontSize
					wrapMode: Text.Wrap
				}
			}
		}

		RichContent {
			objectName: "goalFileContent"
			visible: dialog.isTextReady
			contentWidth: contentColumn.width
			segments: dialog.segments
			fontSize: Theme.secondaryFontSize
			onImageClicked: image => dialog.openLightbox(image)
		}

		Image {
			id: goalFileImage
			objectName: "goalFileImage"
			visible: dialog.isImageReady
			width: contentColumn.width
			height: implicitWidth > 0 ? Math.min(implicitHeight * width / implicitWidth, Math.max(1, dialog.height * 0.6)) : 0
			source: dialog.isImageReady ? String(dialog.file.sourceUrl ?? "") : ""
			fillMode: Image.PreserveAspectFit
			asynchronous: true
			cache: false

			Accessible.role: Accessible.Button
			Accessible.name: qsTr("Open %1 in the image viewer").arg(dialog.fileName)
			Accessible.onPressAction: dialog.openImageLightbox()

			onStatusChanged: {
				if (status === Image.Error && dialog.isImageReady) {
					dialog.errorText = qsTr("The image could not be decoded.")
					dialog.phase = dialog.phaseError
				}
			}

			HoverHandler {
				enabled: dialog.isImageReady
				cursorShape: Qt.PointingHandCursor
			}
			TapHandler {
				enabled: dialog.isImageReady
				onTapped: dialog.openImageLightbox()
			}
			TapHandler {
				acceptedButtons: Qt.RightButton
				enabled: dialog.isImageReady && goalFileImage.status === Image.Ready
					&& Boolean(goalFileImage.source.toString()) && imageActions.available
				onTapped: eventPoint => {
					const capturedUrl = goalFileImage.source.toString()
					const capturedName = dialog.fileName
					const capturedAttempt = dialog.loadAttempt
					imageActions.openAt(goalFileImage, eventPoint.position, {
						sourceUrl: capturedUrl,
						name: capturedName
					}, () => dialog.isImageReady
						&& dialog.loadAttempt === capturedAttempt
						&& goalFileImage.status === Image.Ready
						&& goalFileImage.source.toString() === capturedUrl)
				}
			}
		}
	}

	buttons: [
		DialogButton {
			objectName: "goalFileRetry"
			visible: dialog.phase === dialog.phaseError
			text: qsTr("Retry")
			onClicked: dialog.load()
		},
		DialogButton {
			text: qsTr("Close")
			kind: DialogButton.Primary
			onClicked: dialog.close()
		}
	]

	DialogLightbox {
		id: dialogLightbox
		hostDialog: dialog
		sessionId: dialog.sessionId
	}

	ImageActions { id: imageActions }
}
