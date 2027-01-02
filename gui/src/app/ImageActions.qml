pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls
import QtQuick.Dialogs
import RefGui

// Non-visual context-menu and save-dialog helper for image and diagram export.
// Instantiates ContextMenu and FileDialog lazily on demand.
Item {
	id: root

	property bool overLightbox: false
	property string errorText: ""
	property string noticeText: ""
	readonly property bool available: typeof ImageExport !== "undefined" && ImageExport !== null
	readonly property bool menuOpen: Boolean(menuLoader.item && menuLoader.item.opened)

	property Item pendingOwner: null
	property var pendingSource: null
	property var pendingValidator: null
	property Item activeOwner: null

	signal menuClosed()

	width: 0
	height: 0
	visible: false

	function messageForCode(code) {
		switch (String(code ?? "")) {
		case "busy":
			return qsTr("Another image export is already in progress.")
		case "expired":
			return qsTr("This image is no longer available. Reopen it and try again.")
		case "limit_exceeded":
			return qsTr("The image is too large to copy. Try saving it instead.")
		case "decode_failed":
			return qsTr("Could not prepare this image.")
		case "extension_mismatch":
			return qsTr("The file extension does not match the image format.")
		case "invalid_destination":
			return qsTr("Choose a local file to save the image.")
		case "write_failed":
			return qsTr("Could not save the image file.")
		case "clipboard_unavailable":
			return qsTr("The system clipboard is not available.")
		case "timeout":
			return qsTr("Diagram rendering timed out. Try again.")
		case "invalid_source":
			return qsTr("This image cannot be exported.")
		default:
			return qsTr("Could not export the image.")
		}
	}

	function noticeForCode(code) {
		if (String(code ?? "") === "scaled_limit")
			return qsTr("Diagram scaled to fit the 4096 px limit.")
		return ""
	}

	function reportError(code) {
		const text = messageForCode(code)
		errorText = text
		noticeText = ""
		if (!overLightbox && typeof Workspace !== "undefined" && Workspace)
			Workspace.showToast("error", text)
	}

	function reportNotice(code) {
		const text = noticeForCode(code)
		if (text === "")
			return
		noticeText = text
		if (!overLightbox && typeof Workspace !== "undefined" && Workspace)
			Workspace.showToast("info", text)
	}

	function openAt(owner, point, source, validator) {
		if (!available || !owner || !source)
			return
		const win = owner.Window.window
		if (!win)
			return
		const overlay = owner.Overlay.overlay ?? win.contentItem
		if (!overlay)
			return

		errorText = ""
		noticeText = ""
		pendingOwner = owner
		pendingSource = source
		pendingValidator = validator || null

		const url = source.sourceUrl ? String(source.sourceUrl) : ""
		const isDiagram = url.startsWith("image://mermaid/")
		const items = isDiagram
			? [
				{ text: qsTr("Copy image"), action: "copy" },
				{ text: qsTr("Save as PNG…"), action: "savePng" },
				{ text: qsTr("Save as SVG…"), action: "saveSvg" }
			]
			: [
				{ text: qsTr("Copy image"), action: "copy" },
				{ text: qsTr("Save image as…"), action: "save" }
			]

		menuLoader.active = true
		const menu = menuLoader.item
		if (!menu)
			return
		menu.parent = overlay
		menu.entries = items
		const mapped = owner.mapToItem(overlay, point.x, point.y)
		const menuW = Math.max(menu.width, menu.minMenuWidth * menu.uiScale)
		const menuH = Math.max(menu.height, (items.length * 34 + 8) * menu.uiScale)
		const clampedX = Math.max(4, Math.min(mapped.x, Math.max(4, overlay.width - menuW - 4)))
		const clampedY = Math.max(4, Math.min(mapped.y, Math.max(4, overlay.height - menuH - 4)))
		menu.openAt(Qt.point(clampedX, clampedY))
	}

	function closeMenu() {
		if (menuLoader.item && menuLoader.item.opened)
			menuLoader.item.close()
	}

	function cancel(owner) {
		closeMenu()
		pendingOwner = null
		pendingSource = null
		pendingValidator = null
		errorText = ""
		noticeText = ""
		if (saveDialogLoader.item && saveDialogLoader.item.visible)
			saveDialogLoader.item.close()
		const target = owner || activeOwner
		if (available && target && (!owner || activeOwner === owner)) {
			ImageExport.cancel(target)
			if (!owner || activeOwner === owner)
				activeOwner = null
		}
	}

	Component.onDestruction: {
		if (available && activeOwner)
			ImageExport.cancel(activeOwner)
		activeOwner = null
	}

	Loader {
		id: menuLoader
		active: false
		sourceComponent: ContextMenu {
			id: contextMenu
			objectName: "imageActionsMenu"
			onTriggered: index => {
				const owner = root.pendingOwner
				const source = root.pendingSource
				const validator = root.pendingValidator
				const entry = contextMenu.entries[index]
				root.pendingOwner = null
				root.pendingSource = null
				root.pendingValidator = null
				if (!owner || !source || !entry || !root.available)
					return
				if (validator && !validator()) {
					root.reportError("expired")
					return
				}
				root.activeOwner = owner
				if (entry.action === "copy") {
					ImageExport.prepare(owner, source, false)
				} else if (entry.action === "save") {
					ImageExport.prepare(owner, source, true)
				} else if (entry.action === "savePng") {
					ImageExport.prepare(owner, Object.assign({}, source, { preferredFormat: "png" }), true)
				} else if (entry.action === "saveSvg") {
					ImageExport.prepare(owner, Object.assign({}, source, { preferredFormat: "svg" }), true)
				}
			}
			onClosed: root.menuClosed()
		}
	}

	Loader {
		id: saveDialogLoader
		active: false
		sourceComponent: FileDialog {
			id: saveDialog
			objectName: "imageExportSaveDialog"
			title: qsTr("Save image")
			fileMode: FileDialog.SaveFile
			property string defaultStem: ""
			property string lastAutoExt: ""
			readonly property int selectedFilterIndex: selectedNameFilter.index

			function extensionForFilter(filterStr) {
				const s = String(filterStr ?? "").toLowerCase()
				if (s.indexOf("*.svg") >= 0 && s.indexOf("*.png") < 0)
					return "svg"
				if (s.indexOf("*.png") >= 0)
					return "png"
				if (s.indexOf("*.jpg") >= 0 || s.indexOf("*.jpeg") >= 0)
					return "jpg"
				if (s.indexOf("*.gif") >= 0)
					return "gif"
				if (s.indexOf("*.webp") >= 0)
					return "webp"
				return ""
			}

			onSelectedFilterIndexChanged: {
				if (!visible || defaultStem === "" || lastAutoExt === "")
					return
				if (selectedFilterIndex < 0 || selectedFilterIndex >= nameFilters.length)
					return
				const nextExt = extensionForFilter(nameFilters[selectedFilterIndex])
				if (nextExt === "" || nextExt === lastAutoExt)
					return
				const cur = selectedFile.toString()
				const suffix = "/" + defaultStem + "." + lastAutoExt
				if (cur.toLowerCase().endsWith(suffix.toLowerCase())) {
					const prefix = cur.slice(0, cur.length - lastAutoExt.length)
					lastAutoExt = nextExt
					selectedFile = prefix + nextExt
				}
			}

			onAccepted: {
				const owner = root.activeOwner
				if (owner && root.available)
					ImageExport.save(owner, selectedFile, selectedNameFilter.index)
			}

			onRejected: {
				const owner = root.activeOwner
				root.activeOwner = null
				if (owner && root.available)
					ImageExport.cancel(owner)
			}
		}
	}

	Connections {
		target: root.available ? ImageExport : null
		function onSaveReady(owner, suggestedFile, filters) {
			if (!owner || owner !== root.activeOwner)
				return
			saveDialogLoader.active = true
			const dialog = saveDialogLoader.item
			if (!dialog)
				return
			const urlStr = suggestedFile.toString()
			const slash = urlStr.lastIndexOf("/")
			const fileName = slash >= 0 ? urlStr.slice(slash + 1) : urlStr
			const dot = fileName.lastIndexOf(".")
			dialog.nameFilters = filters
			dialog.defaultStem = dot > 0 ? fileName.slice(0, dot) : fileName
			dialog.lastAutoExt = dot > 0 ? fileName.slice(dot + 1).toLowerCase() : ""
			dialog.selectedFile = suggestedFile
			dialog.open()
		}
		function onFailed(owner, code) {
			if (!owner || owner !== root.activeOwner)
				return
			root.activeOwner = null
			root.reportError(code)
		}
		function onNotice(owner, code) {
			if (!owner || owner !== root.activeOwner)
				return
			root.reportNotice(code)
		}
		function onFinished(owner) {
			if (!owner || owner !== root.activeOwner)
				return
			root.activeOwner = null
		}
	}
}
