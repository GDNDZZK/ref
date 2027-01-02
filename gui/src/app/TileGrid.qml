pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls
import RefGui

// Split view: the tiles on a grid, about square as far as tiles of the minimum width fit, with
// more columns when those keep every tile on one page. The rows alternate direction (a serpentine),
// so that tiles of one task tree stay one run; the tiles of a partly filled last row share its
// width in their row's direction. When the grid is taller than the area it scrolls.
Item {
	id: grid

	readonly property int count: Workspace.tileStage.placed
	property string activeZoomedId: ""
	readonly property bool zoomed: activeZoomedId !== ""
	// Whether any tile is on screen, also one that is leaving.
	readonly property bool occupied: repeater.count > 0
	property bool lightboxOpen: false
	readonly property int padding: Theme.tilePadding
	readonly property int gap: Theme.tileGap
	// Room kept free at the top for the window buttons.
	property int topInset: 0
	readonly property int contentTop: padding + topInset
	property bool sidebarAnimating: false
	property real minAreaWidth: width
	readonly property real stableWidth: sidebarAnimating ? minAreaWidth : width
	readonly property int columns: columnsFor(width)
	readonly property int rows: Math.ceil(count / columns)
	readonly property real tileHeight: rows === 0 ? 0 : Math.max(Theme.tileMinHeight, (height - contentTop - padding - (rows - 1) * gap) / rows)
	readonly property real gridHeight: rows === 0 ? 0 : contentTop + padding + rows * tileHeight + (rows - 1) * gap

	clip: true
	opacity: Workspace.splitView ? 1 : 0

	Behavior on opacity {
		NumberAnimation {
			duration: Motion.standard
			easing.type: Workspace.splitView ? Motion.ease : Motion.exitEase
		}
	}
	// Tiles that leave stay until their exit animation is over.
	Binding {
		target: Workspace.tileStage
		property: "lingerMs"
		value: Motion.slow
	}

	// About square. When that would scroll, just enough columns for one page, else all that fit.
	function columnsFor(areaWidth: real): int {
		const fitColumns = Math.max(1, Math.floor((areaWidth - 2 * padding + gap) / (Theme.tileMinWidth + gap)))
		const fitRows = Math.max(1, Math.floor((height - contentTop - padding + gap) / (Theme.tileMinHeight + gap)))
		const squareColumns = Math.max(1, Math.min(Math.ceil(Math.sqrt(count)), fitColumns))
		if (Math.ceil(count / squareColumns) <= fitRows)
			return squareColumns
		return Math.min(fitColumns, Math.ceil(count / fitRows))
	}

	function syncLightboxOpen() {
		for (let i = 0; i < repeater.count; ++i) {
			const tile = repeater.itemAt(i) as Tile
			if (tile && tile.lightboxOpen) {
				lightboxOpen = true
				return
			}
		}
		lightboxOpen = false
	}

	function findTile(sessionId: string): Tile {
		if (sessionId === "")
			return null
		for (let i = 0; i < repeater.count; ++i) {
			const tile = repeater.itemAt(i) as Tile
			if (tile && tile.sessionId === sessionId && !tile.leaving)
				return tile
		}
		return null
	}

	function applyZoom(next: string): void {
		const old = activeZoomedId
		if (old === next)
			return
		const direct = old !== "" && next !== "" && old !== next
		if (direct) {
			const outgoing = findTile(old)
			const incoming = findTile(next)
			if (outgoing)
				outgoing.prepareSwap(true)
			if (incoming)
				incoming.prepareSwap(false)
			activeZoomedId = next
			if (outgoing)
				outgoing.syncSwapLayout()
			if (incoming)
				incoming.syncSwapLayout()
			if (outgoing)
				outgoing.armSwap()
			if (incoming)
				incoming.armSwap()
			return
		}
		for (let i = 0; i < repeater.count; ++i) {
			const tile = repeater.itemAt(i) as Tile
			if (!tile)
				continue
			if (tile.expanded)
				tile.releaseSwapForUnzoom()
			else if (tile.swapSnap || tile.holdFullscreen || tile.swapArmed)
				tile.resetSwapToGrid()
		}
		activeZoomedId = next
		if (!grid.zoomed)
			flick.contentY = Math.min(flick.contentY, Math.max(0, grid.gridHeight - flick.height))
	}

	function syncSplitEntry(): void {
		const next = Workspace.zoomedId
		for (let i = 0; i < repeater.count; ++i) {
			const tile = repeater.itemAt(i) as Tile
			if (!tile)
				continue
			if (next === "" || tile.sessionId !== next)
				tile.prepareSnapToGrid()
		}
		const target = next !== "" ? findTile(next) : null
		if (target)
			target.prepareSwap(false)
		activeZoomedId = next
		flick.contentY = 0
		for (let i = 0; i < repeater.count; ++i) {
			const tile = repeater.itemAt(i) as Tile
			if (!tile)
				continue
			if (tile === target) {
				tile.syncSwapLayout()
				tile.armSwap()
			} else if (tile.swapSnap || tile.holdFullscreen || tile.swapArmed) {
				tile.finishSnapToGrid()
			}
		}
	}

	// Puts the keyboard in the input box of the focused tile.
	function focusFocused() {
		for (let i = 0; i < repeater.count; ++i) {
			const tile = repeater.itemAt(i) as Tile
			if (tile && tile.focused && !tile.othersZoomed)
				tile.focusPane()
		}
	}

	// Focuses the nearest tile in the direction (dx, dy), each -1, 0 or 1. Distance counts
	// twice as much across the direction as along it, so a neighbour in line wins.
	function moveFocus(dx, dy) {
		if (zoomed)
			return
		let from = null
		for (let i = 0; i < repeater.count; ++i) {
			if ((repeater.itemAt(i) as Tile).focused)
				from = repeater.itemAt(i) as Tile
		}
		if (from === null) {
			for (let i = 0; i < repeater.count; ++i) {
				const tile = repeater.itemAt(i) as Tile
				if (!tile.leaving) {
					Workspace.focusTile(tile.sessionId)
					return
				}
			}
			return
		}
		const crossWeight = 2
		let best = null
		let bestCost = Infinity
		for (let i = 0; i < repeater.count; ++i) {
			const tile = repeater.itemAt(i) as Tile
			const deltaX = (tile.placedSlot.x + tile.placedSlot.width / 2) - (from.placedSlot.x + from.placedSlot.width / 2)
			const deltaY = (tile.placedSlot.y + tile.placedSlot.height / 2) - (from.placedSlot.y + from.placedSlot.height / 2)
			const along = deltaX * dx + deltaY * dy
			if (tile === from || tile.leaving || along <= 0)
				continue
			const across = Math.abs(deltaX * dy + deltaY * dx)
			const cost = along + crossWeight * across
			if (cost < bestCost) {
				best = tile
				bestCost = cost
			}
		}
		if (best !== null)
			Workspace.focusTile(best.sessionId)
	}

	Component.onCompleted: {
		const initial = Workspace.splitView ? Workspace.zoomedId : ""
		if (initial !== "") {
			const target = findTile(initial)
			if (target)
				target.prepareSwap(false)
			activeZoomedId = initial
			if (target) {
				target.syncSwapLayout()
				target.armSwap()
			}
		}
	}

	Flickable {
		id: flick
		anchors.fill: parent
		contentWidth: width
		contentHeight: grid.zoomed ? Math.max(grid.gridHeight, flick.contentY + height) : grid.gridHeight
		interactive: !grid.zoomed
		boundsBehavior: Flickable.StopAtBounds
		// Mouse drags belong to the tiles, else the grid steals them; wheel, touchpad and touch still scroll.
		acceptedButtons: Qt.NoButton

		ScrollBar.vertical: ThemedScrollBar {
			visible: !grid.zoomed
			scrollActive: flickScroller.active
		}
		SmoothScroller {
			id: flickScroller
			parent: flick
			target: flick
			enabled: !grid.zoomed
		}
		Connections {
			target: Workspace
			function onZoomedChanged() {
				if (!Workspace.splitView)
					return
				grid.applyZoom(Workspace.zoomedId)
			}
			function onSplitViewChanged() {
				if (Workspace.splitView)
					grid.syncSplitEntry()
			}
		}

		Repeater {
			id: repeater
			model: Workspace.tileStage
			onItemAdded: (index, item) => {
				grid.syncLightboxOpen()
				const added = item as Tile
				if (added && !added.leaving && grid.activeZoomedId !== "" && added.sessionId === grid.activeZoomedId) {
					added.prepareSwap(false)
					added.syncSwapLayout()
					added.armSwap()
				}
			}
			onItemRemoved: grid.syncLightboxOpen()
			delegate: Tile {
				id: tile
				onLightboxOpenChanged: grid.syncLightboxOpen()

				readonly property int row: Math.floor(place / grid.columns)
				readonly property int inRow: Math.max(1, row === grid.rows - 1 ? grid.count - row * grid.columns : grid.columns)
				readonly property real slotWidth: (grid.width - 2 * grid.padding - (inRow - 1) * grid.gap) / inRow
				// Every other row runs right to left: its first tile sits at the right.
				readonly property int column: row % 2 === 0 ? place - row * grid.columns : inRow - 1 - (place - row * grid.columns)
				readonly property int stableColumns: grid.columnsFor(grid.stableWidth)
				readonly property int stableRows: Math.ceil(grid.count / stableColumns)
				readonly property int stableRow: Math.floor(place / stableColumns)
				readonly property int stableInRow: Math.max(1, stableRow === stableRows - 1 ? grid.count - stableRow * stableColumns : stableColumns)
				readonly property real stableSlotWidth: (grid.stableWidth - 2 * grid.padding - (stableInRow - 1) * grid.gap) / stableInRow

				slot: Qt.rect(grid.padding + column * (slotWidth + grid.gap),
				              grid.contentTop + row * (grid.tileHeight + grid.gap),
				              slotWidth,
				              grid.tileHeight)
				zoomed: grid.activeZoomedId === tile.sessionId
				anyZoomed: grid.zoomed
				sidebarAnimating: grid.sidebarAnimating
				stableWidth: tile.visualFullscreen ? grid.stableWidth : stableSlotWidth
				zoomRect: Qt.rect(0, flick.contentY, grid.width, grid.height)
			}
		}

		TapHandler {
			acceptedButtons: Qt.LeftButton
			enabled: Workspace.focusedTileId !== "" && !grid.zoomed
			onTapped: eventPoint => {
				const p = flick.mapToItem(flick.contentItem, eventPoint.position)
				for (let i = 0; i < repeater.count; ++i) {
					const tile = repeater.itemAt(i) as Tile
					if (!tile.leaving && p.x >= tile.x && p.x <= tile.x + tile.width && p.y >= tile.y && p.y <= tile.y + tile.height)
						return
				}
				Workspace.focusTile("")
			}
		}
	}

	Column {
		anchors.centerIn: parent
		spacing: 12
		opacity: grid.count === 0 && Workspace.splitView ? 1 : 0
		visible: opacity > 0

		Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
		Text {
			textFormat: Text.PlainText
			anchors.horizontalCenter: parent.horizontalCenter
			text: Workspace.splitFilter !== "all"
				? qsTr("No matching background sessions")
				: (Workspace.readOnly ? qsTr("Observer mode") : qsTr("No background sessions"))
			color: Workspace.readOnly && Workspace.splitFilter === "all" ? Theme.text : Theme.textMuted
			font.pixelSize: Theme.fontSize
		}
		Text {
			textFormat: Text.PlainText
			anchors.horizontalCenter: parent.horizontalCenter
			visible: Workspace.readOnly && Workspace.splitFilter === "all"
			text: qsTr("Waiting for active sessions…")
			color: Theme.textMuted
			font.pixelSize: Theme.smallFontSize
		}
		Row {
			anchors.horizontalCenter: parent.horizontalCenter
			visible: Workspace.splitFilter !== "all" || !Workspace.readOnly
			spacing: 8

			TextButton {
				visible: Workspace.splitFilter !== "all"
				text: qsTr("Show all")
				onClicked: Workspace.setSplitFilter("all")
			}
			TextButton {
				visible: !Workspace.readOnly
				text: qsTr("New session")
				onClicked: Commands.run(CommandId.newSession)
			}
		}
	}
}
