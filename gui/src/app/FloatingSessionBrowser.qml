pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls
import RefGui

// Detached floating-panel browser mirroring the sidebar's Running and History sections.
Item {
	id: browser

	property bool panelActive: false
	property bool dragEnabled: true
	property string draggingSessionId: ""
	property bool ready: false
	property bool sectionAnimating: false

	readonly property bool reorderingRunning: draggingSessionId !== ""
	readonly property bool resizingSections: runningResizeDrag.active
	readonly property int topPadding: 4
	readonly property int searchHeight: 32
	readonly property int historyGap: 8
	readonly property int runningRowSpacing: 2
	readonly property real minRunningHeight: Theme.sidebarMinRunningRows * (Theme.sidebarRowHeight + runningRowSpacing)
	readonly property real minHistoryHeight: Theme.sidebarMinHistoryRows * Theme.sidebarHistoryRowHeight
	readonly property real chromeHeight: topPadding + 2 * Theme.sidebarSectionHeight
	readonly property real bodySpace: Math.max(0, height - chromeHeight)
	readonly property real historyOverhead: searchHeight + historyGap
	readonly property bool runningExpanded: Workspace.settings.sidebarRunningExpanded
	readonly property bool historyExpanded: Workspace.settings.sidebarHistoryExpanded
	readonly property real reservedHistory: historyExpanded ? (historyOverhead + minHistoryHeight) : 0
	readonly property real minCustomRunningHeight: Theme.sidebarRowHeight
	readonly property real minCustomHistoryHeight: historyOverhead + Theme.sidebarHistoryRowHeight
	readonly property real maxRunningWithHistory: Math.max(0, bodySpace - minCustomHistoryHeight)
	readonly property real runningMaxHeight: Math.min(maxRunningWithHistory, Math.max(bodySpace - reservedHistory, minRunningHeight))
	readonly property real runningContentHeight: running.count > 0
		? running.count * Theme.sidebarRowHeight + Math.max(0, running.count - 1) * runningRowSpacing
		: 0
	readonly property real runningAutoHeight: Math.max(0, Math.min(runningContentHeight, runningMaxHeight))
	readonly property real customRunningMax: maxRunningWithHistory
	readonly property real runningTargetHeight: {
		if (!runningExpanded || running.count === 0)
			return 0
		if (!historyExpanded)
			return bodySpace
		if (Workspace.settings.sidebarRunningHeight > 0)
			return Math.min(customRunningMax, Math.max(minCustomRunningHeight, Workspace.settings.sidebarRunningHeight))
		return runningAutoHeight
	}
	readonly property real historySpace: Math.max(0, bodySpace - runningTargetHeight)
	readonly property real historyTargetHeight: historyExpanded ? historySpace : 0
	readonly property bool historyFilterActive: Workspace.historyCreatorFilter !== "all" || Workspace.historyCurrentDir
	readonly property string emptyHistoryText: {
		if (Workspace.connectionState !== "connected" && Workspace.connectionText !== "")
			return Workspace.connectionText
		if (!Workspace.historyLoaded)
			return qsTr("Loading…")
		return (searchInput.text !== "" || historyFilterActive) ? qsTr("No matching sessions") : qsTr("No earlier sessions")
	}

	function triggerSectionAnimation() {
		if (!ready)
			return
		sectionAnimating = true
		sectionAnimTimer.restart()
	}

	onPanelActiveChanged: {
		if (panelActive) {
			Workspace.setHistoryAtTop(history.atTop)
		} else {
			draggingSessionId = ""
			if (historyFilterMenu.visible)
				historyFilterMenu.close()
		}
	}
	onRunningExpandedChanged: triggerSectionAnimation()
	onHistoryExpandedChanged: {
		if (!historyExpanded && searchInput.activeFocus)
			searchInput.focus = false
		triggerSectionAnimation()
	}
	Component.onCompleted: {
		if (searchInput.text !== Workspace.historySearch)
			searchInput.text = Workspace.historySearch
		ready = true
	}

	clip: true

	Timer {
		id: sectionAnimTimer
		interval: Motion.standard + 60
		onTriggered: browser.sectionAnimating = false
	}

	component SectionHeader: Item {
		id: sectionHeader

		required property string text
		required property bool expanded
		property bool ready: false
		signal toggled()

		width: parent.width
		height: Theme.sidebarSectionHeight
		activeFocusOnTab: true
		Accessible.role: Accessible.Button
		Accessible.name: text
		Accessible.onPressAction: toggled()
		Keys.onReturnPressed: event => {
			toggled()
			event.accepted = true
		}
		Keys.onEnterPressed: event => {
			toggled()
			event.accepted = true
		}
		Keys.onSpacePressed: event => {
			toggled()
			event.accepted = true
		}

		Rectangle {
			anchors { fill: parent; leftMargin: Theme.sidebarPadding; rightMargin: Theme.sidebarPadding }
			radius: Theme.radiusSmall
			color: headerHover.hovered ? Theme.surfaceHover : "transparent"
			border.width: 1
			border.color: sectionHeader.activeFocus ? Theme.accentText : "transparent"

			Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
			Behavior on border.color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		}

		Text {
			textFormat: Text.PlainText
			anchors { left: parent.left; leftMargin: Theme.listLabelInset; right: chevron.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
			text: sectionHeader.text
			color: Theme.textMuted
			font.pixelSize: Theme.smallFontSize
			elide: Text.ElideRight
		}

		Chevron {
			id: chevron
			anchors { right: parent.right; rightMargin: 16; verticalCenter: parent.verticalCenter }
			color: Theme.textMuted
			rotation: sectionHeader.expanded ? 90 : 0

			Behavior on rotation {
				enabled: sectionHeader.ready
				NumberAnimation { duration: Motion.standard; easing.type: Motion.ease }
			}
		}

		HoverHandler {
			id: headerHover
			cursorShape: Qt.PointingHandCursor
		}
		TapHandler {
			onTapped: sectionHeader.toggled()
		}
	}

	component FilterMenuItem: Item {
		id: menuItem

		required property string text
		required property bool checked
		readonly property int textInset: 12
		readonly property int checkSize: 16
		signal triggered()

		width: parent ? parent.width : 196
		height: 30

		Rectangle {
			anchors.fill: parent
			radius: Theme.radiusSmall + 2
			color: itemMouse.containsMouse ? Theme.surfaceHover : "transparent"

			Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		}

		Icon {
			anchors { left: parent.left; leftMargin: menuItem.textInset; verticalCenter: parent.verticalCenter }
			name: "check"
			size: menuItem.checkSize
			color: Theme.accentText
			visible: menuItem.checked
		}

		Text {
			textFormat: Text.PlainText
			anchors {
				left: parent.left
				leftMargin: menuItem.textInset + menuItem.checkSize + 8
				right: parent.right
				rightMargin: menuItem.textInset
				verticalCenter: parent.verticalCenter
			}
			text: menuItem.text
			color: menuItem.checked ? Theme.accentText : Theme.text
			font.pixelSize: Theme.secondaryFontSize
			elide: Text.ElideRight
		}

		MouseArea {
			id: itemMouse
			anchors.fill: parent
			hoverEnabled: true
			cursorShape: Qt.PointingHandCursor
			onClicked: menuItem.triggered()
		}
	}

	SectionHeader {
		id: runningHeader
		objectName: "floatingRunningSectionHeader"
		y: browser.topPadding
		text: qsTr("Running")
		expanded: browser.runningExpanded
		ready: browser.ready
		onToggled: {
			browser.triggerSectionAnimation()
			Workspace.settings.sidebarRunningExpanded = !Workspace.settings.sidebarRunningExpanded
		}
	}

	ListView {
		id: running
		objectName: "floatingSessionList"
		anchors.top: runningHeader.bottom
		width: parent.width
		height: browser.runningTargetHeight
		visible: height > 0
		enabled: browser.runningExpanded && browser.panelActive
		model: Workspace.sessions
		spacing: browser.runningRowSpacing
		clip: true
		boundsBehavior: Flickable.StopAtBounds
		interactive: !browser.reorderingRunning

		delegate: SessionRow {
			objectName: "floatingSessionRow"
			anyDragging: browser.reorderingRunning
			pinnedCount: Workspace.sessions.pinnedCount
			onDragActiveChanged: (sessionId, active) => {
				if (active)
					browser.draggingSessionId = sessionId
				else if (browser.draggingSessionId === sessionId)
					browser.draggingSessionId = ""
			}
			onReorderRequested: (sessionId, toIndex) => Workspace.moveRunningSession(sessionId, toIndex)
		}

		Behavior on height {
			enabled: browser.ready && browser.sectionAnimating && !browser.resizingSections
			NumberAnimation { duration: Motion.standard; easing.type: Motion.ease }
		}
		add: Transition {
			ParallelAnimation {
				NumberAnimation { property: "opacity"; from: 0; to: 1; duration: Motion.standard; easing.type: Motion.ease }
				NumberAnimation { property: "scale"; from: Motion.popScale - 0.01; to: 1; duration: Motion.standard; easing.type: Motion.ease }
			}
		}
		remove: Transition {
			ParallelAnimation {
				NumberAnimation { property: "opacity"; to: 0; duration: Motion.standard; easing.type: Motion.exitEase }
				NumberAnimation { property: "scale"; to: Motion.tileExitScale; duration: Motion.standard; easing.type: Motion.exitEase }
			}
		}
		// A row displaced while it enters is not finished by the add transition: it ends at full opacity and scale here.
		displaced: Transition {
			NumberAnimation { property: "y"; duration: Motion.standard; easing.type: Motion.ease }
			NumberAnimation { property: "opacity"; to: 1; duration: Motion.standard; easing.type: Motion.ease }
			NumberAnimation { property: "scale"; to: 1; duration: Motion.standard; easing.type: Motion.ease }
		}
		move: Transition {
			NumberAnimation { property: "y"; duration: Motion.standard; easing.type: Motion.ease }
		}
		moveDisplaced: Transition {
			NumberAnimation { property: "y"; duration: Motion.standard; easing.type: Motion.ease }
		}

		ScrollBar.vertical: ThemedScrollBar { scrollActive: runningScroller.active }
		SmoothScroller {
			id: runningScroller
			parent: running
			target: running
			enabled: browser.runningExpanded && browser.panelActive
		}
	}

	Item {
		id: runningResizeHandle
		objectName: "floatingRunningResizeHandle"
		anchors { left: parent.left; right: parent.right; verticalCenter: running.bottom }
		height: 6
		z: 5
		visible: browser.runningExpanded && browser.historyExpanded && running.count > 0
		property real startHeight: running.height
		property real startLocalY: 0

		function updateHeight(sceneY) {
			const localY = browser.mapFromItem(null, 0, sceneY).y
			const raw = runningResizeHandle.startHeight + (localY - runningResizeHandle.startLocalY)
			const minH = Math.min(browser.minCustomRunningHeight, browser.customRunningMax)
			Workspace.settings.sidebarRunningHeight = Math.round(Math.max(minH, Math.min(browser.customRunningMax, raw)))
		}

		Rectangle {
			anchors.verticalCenter: parent.verticalCenter
			width: parent.width
			height: 2
			color: Theme.accentText
			opacity: runningResizeHover.hovered || runningResizeDrag.active ? 1 : 0

			Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		}
		HoverHandler {
			id: runningResizeHover
			cursorShape: Qt.SplitVCursor
		}
		DragHandler {
			id: runningResizeDrag
			enabled: browser.dragEnabled && runningResizeHandle.visible
			target: null
			xAxis.enabled: false
			dragThreshold: 2
			grabPermissions: PointerHandler.CanTakeOverFromAnything
			onActiveChanged: {
				if (active) {
					runningResizeHandle.startHeight = running.height
					runningResizeHandle.startLocalY = browser.mapFromItem(null, 0, centroid.scenePressPosition.y).y
					runningResizeHandle.updateHeight(centroid.scenePosition.y)
				}
			}
			onCentroidChanged: {
				if (active)
					runningResizeHandle.updateHeight(centroid.scenePosition.y)
			}
		}
		TapHandler {
			enabled: browser.dragEnabled && runningResizeHandle.visible
			gesturePolicy: TapHandler.ReleaseWithinBounds
			grabPermissions: PointerHandler.CanTakeOverFromAnything | PointerHandler.ApprovesTakeOverByHandlersOfDifferentType
			onDoubleTapped: Workspace.settings.sidebarRunningHeight = 0
		}
	}

	SectionHeader {
		id: historyHeader
		objectName: "floatingHistorySectionHeader"
		anchors.top: running.bottom
		text: qsTr("History")
		expanded: browser.historyExpanded
		ready: browser.ready
		onToggled: {
			browser.triggerSectionAnimation()
			Workspace.settings.sidebarHistoryExpanded = !Workspace.settings.sidebarHistoryExpanded
		}
	}

	Item {
		id: historyBody
		anchors.top: historyHeader.bottom
		width: parent.width
		height: browser.historyTargetHeight
		clip: true
		visible: height > 0
		enabled: browser.historyExpanded && browser.panelActive

		Behavior on height {
			enabled: browser.ready && browser.sectionAnimating && !browser.resizingSections
			NumberAnimation { duration: Motion.standard; easing.type: Motion.ease }
		}

		// Keep inner geometry at full height so search and history never squeeze below zero during fold.
		Item {
			width: parent.width
			height: Math.max(browser.historyOverhead, browser.historyTargetHeight, historyBody.height)

			Rectangle {
				id: search
				anchors.top: parent.top
				x: Theme.sidebarPadding
				width: parent.width - 2 * Theme.sidebarPadding
				height: browser.searchHeight
				radius: 16
				color: Theme.surface
				border.color: searchInput.activeFocus ? Theme.accentText : Theme.border

				Behavior on border.color { ColorAnimation { duration: Motion.standard; easing.type: Motion.ease } }

				Icon {
					x: 10
					anchors.verticalCenter: parent.verticalCenter
					name: "search"
					size: 16
					color: Theme.textMuted
				}

				TextInput {
					id: searchInput
					objectName: "floatingHistorySearchInput"
					anchors {
						left: parent.left
						leftMargin: 34
						right: clear.visible ? clear.left : filterButton.left
						rightMargin: 6
						verticalCenter: parent.verticalCenter
					}
					color: Theme.text
					selectionColor: Theme.selection
					selectedTextColor: Theme.text
					font.pixelSize: Theme.captionFontSize
					clip: true
					Accessible.name: qsTr("Search history")
					onTextChanged: {
						if (text.trim() !== Workspace.historySearch)
							Workspace.setHistorySearch(text)
					}

					Connections {
						target: Workspace
						function onHistorySearchChanged() {
							if (searchInput.text.trim() !== Workspace.historySearch)
								searchInput.text = Workspace.historySearch
						}
					}

					PlaceholderText {
						anchors.fill: parent
						textInput: searchInput
						text: qsTr("Search history")
						font.pixelSize: Theme.captionFontSize
					}
				}

				IconButton {
					id: clear
					anchors { right: filterButton.left; rightMargin: 2; verticalCenter: parent.verticalCenter }
					buttonSize: 22
					iconName: "close"
					iconSize: 16
					opacity: searchInput.text !== "" ? 1 : 0
					visible: opacity > 0
					Accessible.name: qsTr("Clear search")
					onClicked: searchInput.text = ""

					Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
				}

				IconButton {
					id: filterButton
					objectName: "floatingHistoryFilterButton"
					anchors { right: parent.right; rightMargin: 6; verticalCenter: parent.verticalCenter }
					buttonSize: 22
					iconName: "filter"
					iconSize: 16
					iconColor: browser.historyFilterActive ? Theme.accentText : Theme.textMuted
					tooltipText: qsTr("Filter history")
					Accessible.name: qsTr("Filter history")
					onClicked: historyFilterMenu.visible ? historyFilterMenu.close() : historyFilterMenu.open()

					Popup {
						id: historyFilterMenu
						objectName: "floatingHistoryFilterMenu"
						readonly property int menuPadding: 4
						readonly property int menuWidth: 204

						parent: filterButton
						x: filterButton.width - width
						y: filterButton.height + 6
						width: menuInner.width
						height: menuInner.height
						margins: 8
						padding: 0
						modal: true
						focus: true
						Overlay.modal: Rectangle { color: "transparent" }
						closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutside
						background: null

						enter: Transition {
							NumberAnimation { property: "opacity"; from: 0; to: 1; duration: Motion.quick; easing.type: Motion.ease }
							NumberAnimation { property: "scale"; from: Motion.popScale; to: 1; duration: Motion.quick; easing.type: Motion.ease }
						}
						exit: Transition {
							NumberAnimation { property: "opacity"; to: 0; duration: Motion.quick; easing.type: Motion.ease }
						}

						contentItem: Item {
							// Swallow clicks inside the popup padding so they cannot bleed through to rows underneath.
							MouseArea {
								anchors.fill: parent
							}

							Item {
								id: menuInner
								width: historyFilterMenu.menuWidth
								height: menuColumn.implicitHeight + 2 * historyFilterMenu.menuPadding

								Rectangle {
									anchors.fill: parent
									radius: Theme.radius
									color: Theme.surface
									border.color: Theme.border
								}

								Column {
									id: menuColumn
									x: historyFilterMenu.menuPadding
									y: historyFilterMenu.menuPadding
									width: parent.width - 2 * historyFilterMenu.menuPadding
									spacing: 2

									FilterMenuItem {
										objectName: "floatingHistoryFilterAll"
										text: qsTr("All")
										checked: Workspace.historyCreatorFilter === "all"
										onTriggered: {
											Workspace.setHistoryFilter("all", Workspace.historyCurrentDir)
											historyFilterMenu.close()
										}
									}
									FilterMenuItem {
										objectName: "floatingHistoryFilterUser"
										text: qsTr("User-created")
										checked: Workspace.historyCreatorFilter === "user"
										onTriggered: {
											Workspace.setHistoryFilter("user", Workspace.historyCurrentDir)
											historyFilterMenu.close()
										}
									}
									FilterMenuItem {
										objectName: "floatingHistoryFilterCreator"
										visible: Workspace.historyCreatorFilter === "creator" && Workspace.historyCreatorId !== ""
										text: qsTr("By %1").arg(Workspace.historyCreatorLabel)
										checked: Workspace.historyCreatorFilter === "creator"
										onTriggered: historyFilterMenu.close()
									}
									Rectangle {
										width: parent.width
										height: 1
										color: Theme.border
									}
									FilterMenuItem {
										objectName: "floatingHistoryFilterCurrentDir"
										text: qsTr("Only current directory")
										checked: Workspace.historyCurrentDir
										onTriggered: {
											Workspace.setHistoryFilter(Workspace.historyCreatorFilter, !Workspace.historyCurrentDir, Workspace.historyCreatorId)
											historyFilterMenu.close()
										}
									}
								}
							}
						}
					}
				}
			}

			ListView {
				id: history
				objectName: "floatingHistoryList"
				anchors { top: search.bottom; topMargin: browser.historyGap; bottom: parent.bottom }
				width: parent.width
				model: Workspace.history
				clip: true
				boundsBehavior: Flickable.StopAtBounds
				delegate: HistoryRow { objectName: "floatingHistoryRow" }

				readonly property bool atTop: count === 0 || contentY <= originY + Theme.sidebarHistoryRowHeight
				onAtTopChanged: {
					if (browser.panelActive)
						Workspace.setHistoryAtTop(atTop)
				}
				Component.onCompleted: {
					if (browser.panelActive)
						Workspace.setHistoryAtTop(atTop)
				}

				ScrollBar.vertical: ThemedScrollBar { scrollActive: historyScroller.active }
				SmoothScroller {
					id: historyScroller
					parent: history
					target: history
					enabled: browser.historyExpanded && browser.panelActive
				}

				Connections {
					target: Workspace
					function onHistoryFilterChanged() {
						historyScroller.stop()
						history.positionViewAtBeginning()
					}
					function onHistorySearchChanged() {
						historyScroller.stop()
						history.positionViewAtBeginning()
					}
				}

				Text {
					textFormat: Text.PlainText
					anchors { horizontalCenter: parent.horizontalCenter; top: parent.top; topMargin: 16 }
					visible: history.count === 0
					text: browser.emptyHistoryText
					color: Theme.textMuted
					font.pixelSize: Theme.captionFontSize
				}
			}
		}
	}
}
