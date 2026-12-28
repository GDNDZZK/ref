pragma ComponentBehavior: Bound
// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import QtQml
import QtQuick.Dialogs
import RefGui

Window {
	id: window

	// The session the content area shows. It follows Workspace.current under a crossfade.
	property var shown: null
	property bool restored: false
	property bool allowDirtyWindowClose: false
	property bool radialThemePending: false
	readonly property bool zoomed: Workspace.zoomedId !== ""
	readonly property bool isMac: Qt.platform.os === "osx"
	readonly property bool showWindowControls: !isMac
	readonly property int macTrafficLightInset: 76
	readonly property bool windowBorderShown: !isMac && visibility !== Window.Maximized && visibility !== Window.FullScreen
	readonly property int topButtonY: Math.round((Theme.sidebarHeaderHeight - Theme.buttonHeight) / 2)
	// The theme setting decides; "system" follows the system's color scheme.
	readonly property bool wantsDark: Workspace.settings.theme === ThemeName.dark
		|| (Workspace.settings.theme === ThemeName.system && Application.styleHints.colorScheme === Qt.Dark)
	// Connection trouble, or why no session could be opened; "" when there is nothing to say.
	function noticeText() {
		if (Workspace.connectionText !== "")
			return Workspace.connectionText
		return Workspace.current === null ? Workspace.failureText : ""
	}

	function showSession(session) {
		if (session !== shown)
			shown = session
	}

	Connections {
		target: Workspace

		function onSessionDropped(session) {
			if (window.shown === session)
				window.shown = Workspace.current
		}
	}

	// Puts the keyboard back in the input box of the session in front.
	function focusComposer() {
		if (Workspace.splitView)
			tiles.focusFocused()
		else if (single.item)
			(single.item as SessionPane).focusInput()
	}

	function toggleMaximized() {
		if (visibility === Window.Maximized || visibility === Window.FullScreen)
			showNormal()
		else
			showMaximized()
	}

	function pointInItem(item, scenePos) {
		if (!item.visible)
			return false
		const p = item.mapFromItem(null, scenePos.x, scenePos.y)
		return p.x >= 0 && p.y >= 0 && p.x <= item.width && p.y <= item.height
	}

	function overTopButtons(scenePos) {
		return pointInItem(expand, scenePos)
			|| pointInItem(newSessionButton, scenePos)
			|| pointInItem(splitFilterCapsule, scenePos)
			|| pointInItem(leaveZoomButton, scenePos)
			|| pointInItem(splitButton, scenePos)
			|| pointInItem(floatButton, scenePos)
			|| pointInItem(notifyButton, scenePos)
			|| pointInItem(switchBackendButton, scenePos)
			|| pointInItem(themeToggle, scenePos)
			|| pointInItem(windowControls, scenePos)
	}

	title: "ref"
	flags: isMac
		? (Qt.Window | Qt.ExpandedClientAreaHint | Qt.NoTitleBarBackgroundHint)
		: (Qt.Window | Qt.FramelessWindowHint | Qt.WindowMinMaxButtonsHint | Qt.WindowSystemMenuHint)
	minimumWidth: Theme.windowMinWidth
	minimumHeight: Theme.windowMinHeight
	visible: !Workspace.floatingMode
	color: Theme.background
	Component.onCompleted: {
		width = Workspace.settings.windowWidth
		height = Workspace.settings.windowHeight
		restored = true
		showSession(Workspace.current)
		if (Workspace.settings.loadProblem !== "")
			Workspace.showToast(ToastLevel.warn, Workspace.settings.loadProblem)
	}
	onWidthChanged: if (restored && visibility === Window.Windowed) Workspace.settings.windowWidth = width
	onHeightChanged: if (restored && visibility === Window.Windowed) Workspace.settings.windowHeight = height
	onClosing: close => {
		if (Workspace.smoke || window.allowDirtyWindowClose || Workspace.updateApplying)
			return
		if (!dialogs.requestWindowClose())
			close.accepted = false
	}

	Binding {
		target: Workspace
		property: "windowActive"
		value: window.active || floatingBall.panelActive
	}
	Binding {
		target: Theme
		property: "dark"
		value: window.wantsDark
	}

	Binding {
		target: UiScale
		property: "factor"
		value: Workspace.settings.uiScale / Workspace.startupUiScale
	}

	Connections {
		target: Workspace

		function onCurrentChanged() {
			window.showSession(Workspace.current)
		}
		function onThemeChangeRequested(theme) {
			const useRadial = window.radialThemePending && themeToggle.visible
			window.radialThemePending = false
			if (useRadial) {
				const origin = themeToggle.mapToItem(themeFade, themeToggle.width / 2, themeToggle.height / 2)
				const nextDark = theme === ThemeName.dark
					|| (theme === ThemeName.system && Application.styleHints.colorScheme === Qt.Dark)
				themeFade.runRadial(themeTarget, origin, !nextDark, () => Workspace.settings.theme = theme)
			} else {
				themeFade.run(themeTarget, () => Workspace.settings.theme = theme)
			}
		}
		function onDialogChanged() {
			if (Workspace.dialog === "" && !Workspace.floatingMode)
				window.focusComposer()
		}
		function onNewSessionFolderRequested() {
			folders.open()
		}
		function onFloatingModeChanged() {
			if (!Workspace.floatingMode) {
				window.show()
				window.raise()
				window.requestActivate()
				Qt.callLater(() => window.focusComposer())
			}
		}
	}
	FolderDialog {
		id: folders
		title: qsTr("New session in…")
		onAccepted: Workspace.newSession(Format.localPath(selectedFolder))
	}

	// Every command with a key has a shortcut here, so the keys cannot drift from the registry.
	Instantiator {
		model: Commands

		delegate: Shortcut {
			required property var model
			readonly property bool isZoomCommand: model.commandId === CommandId.uiZoomIn
				|| model.commandId === CommandId.uiZoomOut
				|| model.commandId === CommandId.uiZoomReset

			sequence: model.shortcut
			enabled: model.shortcut !== "" && model.enabled && (
				Workspace.dialog === ""
				|| (Workspace.dialog === DialogId.palette && model.commandId === CommandId.palette)
				|| (Workspace.dialog !== DialogId.palette && isZoomCommand)
			)
			autoRepeat: false
			onActivated: {
				if (Workspace.dialog === DialogId.palette && model.commandId === CommandId.palette)
					Workspace.closeDialog()
				else
					Commands.run(model.commandId)
			}
		}
	}
	Shortcut {
		sequences: ["Ctrl++", "Ctrl+Shift+="]
		enabled: Workspace.dialog !== DialogId.palette
		autoRepeat: false
		onActivated: Commands.run(CommandId.uiZoomIn)
	}
	Shortcut {
		sequence: "Ctrl+T"
		enabled: !Workspace.readOnly && Workspace.dialog === "" && Workspace.frontSession !== null && Workspace.frontSession.composer.variantAvailable
		autoRepeat: false
		onActivated: Workspace.setVariant(Workspace.frontSession.sessionId, "")
	}
	Shortcut {
		sequence: "Escape"
		enabled: Workspace.readOnly && window.zoomed && !dialogs.open && !tiles.lightboxOpen
		autoRepeat: false
		onActivated: Workspace.unzoom()
	}
	Instantiator {
		model: [
			{ key: "Alt+Left", dx: -1, dy: 0 },
			{ key: "Alt+Right", dx: 1, dy: 0 },
			{ key: "Alt+Up", dx: 0, dy: -1 },
			{ key: "Alt+Down", dx: 0, dy: 1 }
		]

		delegate: Shortcut {
			required property var modelData
			sequence: modelData.key
			enabled: Workspace.splitView && Workspace.dialog === ""
			onActivated: tiles.moveFocus(modelData.dx, modelData.dy)
		}
	}

	Item {
		id: scaledRoot
		objectName: "scaledRoot"
		transformOrigin: Item.TopLeft
		scale: UiScale.factor
		width: window.width / scale
		height: window.height / scale
	// Holds everything clipped by the theme crossfade / radial reveal (including topbar buttons, excluding ThemeToggle).
	Item {
		id: themeTarget
		anchors.fill: parent
	Item {
		id: page
		anchors.fill: parent
		enabled: !dialogs.open
		readonly property int minAreaWidth: 320

		// The window color is not part of a grab.
		Rectangle {
			anchors.fill: parent
			color: Theme.background
		}

		Sidebar {
			id: sidebar
			height: parent.height
			preferredWidth: Workspace.settings.sidebarWidth
			maxAllowed: Math.max(Theme.sidebarMinWidth, Math.min(Theme.sidebarMaxWidth, (page.width > 0 ? page.width : Workspace.settings.windowWidth) - page.minAreaWidth))
			width: (!Workspace.readOnly && Workspace.settings.sidebarVisible) ? contentWidth : 0
			visible: !Workspace.readOnly && width > 0
			headerLeftInset: window.isMac ? window.macTrafficLightInset : 0
			dragEnabled: !dialogs.visible
			onCollapseRequested: Commands.run(CommandId.sidebar)
			onMoveRequested: window.startSystemMove()
			onToggleMaximizeRequested: window.toggleMaximized()
			Behavior on width {
				enabled: !Workspace.readOnly && window.restored && !(sidebar.resizing && Workspace.settings.sidebarVisible)
				NumberAnimation { id: sidebarWidthAnim; duration: Motion.standard; easing.type: Motion.ease }
			}
		}

		Item {
			id: area
			x: sidebar.width
			width: parent.width - x
			height: parent.height

			Item {
				id: areaBody
				y: Theme.sidebarHeaderHeight
				width: parent.width
				height: parent.height - y
				clip: true

				BackendBanner {
					id: banner
				}

				Item {
					id: content
					y: banner.shownHeight
					width: parent.width
					height: parent.height - y

					Behavior on y { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

					Loader {
						id: single
						anchors.fill: parent
						active: window.shown !== null
						opacity: Workspace.splitView ? 0 : 1
						visible: opacity > 0
						enabled: !Workspace.splitView

						Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

						sourceComponent: SessionPane {
							session: window.shown
							previewsAllowed: !Workspace.splitView && window.shown === Workspace.current
							layoutWidth: sidebarWidthAnim.running ? Math.max(0, page.width - sidebar.contentWidth) : width
							readOnly: Workspace.readOnly
							keysEnabled: !Workspace.readOnly && !Workspace.splitView
						}
					}

					Column {
						id: emptyState
						readonly property bool active: window.shown === null
							&& Workspace.connectionState === "connected"
							&& Workspace.failureText === ""

						anchors.centerIn: parent
						width: Math.min(parent.width - 2 * Theme.pagePadding, Theme.contentWidth)
						spacing: 12
						opacity: Workspace.splitView ? 0 : 1
						visible: active && opacity > 0
						enabled: active && !Workspace.splitView
						Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

						Text {
							textFormat: Text.PlainText
							anchors.horizontalCenter: parent.horizontalCenter
							text: qsTr("No session open")
							color: Theme.textMuted
							font.pixelSize: Theme.fontSize
						}

						Row {
							anchors.horizontalCenter: parent.horizontalCenter
							visible: !Workspace.readOnly
							spacing: 8

							TextButton {
								text: qsTr("New session in folder…")
								onClicked: Commands.run(CommandId.newSessionIn)
							}

							TextButton {
								text: qsTr("New session")
								onClicked: Commands.run(CommandId.newSession)
							}
						}

						Text {
							id: emptyCwdLabel
							textFormat: Text.PlainText
							anchors.horizontalCenter: parent.horizontalCenter
							width: Math.min(implicitWidth, parent.width)
							text: Format.dirName(Workspace.cwd) !== Workspace.cwd && Format.dirName(Workspace.cwd) !== ""
								? Format.dirName(Workspace.cwd) + " · " + Workspace.cwd
								: Workspace.cwd
							color: Theme.textMuted
							font.pixelSize: Theme.smallFontSize
							font.family: Theme.monoFamily
							elide: Text.ElideMiddle
							visible: Workspace.cwd !== ""

							HoverHandler { id: emptyCwdHover }
							PlainToolTip {
								visible: emptyCwdHover.hovered && emptyCwdLabel.truncated
								text: Workspace.cwd
							}
						}
					}

					TileGrid {
						id: tiles
						anchors.fill: parent
						topInset: 0
						sidebarAnimating: sidebarWidthAnim.running
						minAreaWidth: Math.max(0, page.width - sidebar.contentWidth)
						visible: (Workspace.splitView || occupied) && opacity > 0
						enabled: Workspace.splitView
					}

					// Connection trouble, or why no session could be opened, until it is gone.
					StatusPill {
						text: window.noticeText()
						actionText: Workspace.connectionState === "disconnected" ? qsTr("Switch Backend…") : ""
						onActionClicked: Commands.run(CommandId.backend)
					}
				}
			}

			Rectangle {
				id: titleBar
				width: parent.width
				height: Theme.sidebarHeaderHeight
				color: Theme.background

				readonly property int titleDragThreshold: 4

				component FilterPill: Rectangle {
					id: pillItem
					property string labelText: ""
					property bool active: false
					property string tooltipText: ""
					property real maxPillWidth: 0
					signal activated()

					readonly property int pillHeight: 28
					readonly property int pillPadX: 10

					width: maxPillWidth > 0
						? Math.min(maxPillWidth, pillLabel.implicitWidth + 2 * pillPadX)
						: (pillLabel.implicitWidth + 2 * pillPadX)
					height: pillHeight
					radius: height / 2
					color: active ? Theme.userBubble : (pillHover.hovered ? Theme.surfaceHover : "transparent")
					border.color: active ? Theme.userBubbleBorder : "transparent"

					Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

					Text {
						id: pillLabel
						textFormat: Text.PlainText
						anchors {
							left: parent.left
							right: parent.right
							leftMargin: pillItem.pillPadX
							rightMargin: pillItem.pillPadX
							verticalCenter: parent.verticalCenter
						}
						horizontalAlignment: Text.AlignHCenter
						text: pillItem.labelText
						color: pillItem.active || pillHover.hovered ? Theme.text : Theme.textMuted
						font.pixelSize: Theme.smallFontSize
						elide: Text.ElideRight
					}
					HoverHandler { id: pillHover; cursorShape: Qt.PointingHandCursor }
					TapHandler { onTapped: pillItem.activated() }
					PlainToolTip {
						visible: pillItem.tooltipText !== "" && pillHover.hovered
						text: pillItem.tooltipText
					}
				}

				DragHandler {
					enabled: !dialogs.visible
					target: null
					dragThreshold: titleBar.titleDragThreshold
					onActiveChanged: {
						if (active && !window.overTopButtons(centroid.scenePosition))
							window.startSystemMove()
					}
				}
				TapHandler {
					enabled: !dialogs.visible
					onDoubleTapped: eventPoint => {
						if (!window.overTopButtons(eventPoint.scenePosition))
							window.toggleMaximized()
					}
				}

				Rectangle {
					id: splitFilterCapsule
					objectName: "splitFilterCapsule"

					readonly property int capsuleSideClear: 8
					readonly property int sidebarOpenClear: 12
					readonly property int capsuleMinWidth: 44
					readonly property int capsulePadding: 6
					readonly property int capsuleRowSpacing: 2
					readonly property int capsuleZ: 5
					readonly property int topLeftButtonCount: 2
					readonly property int maxCreatorPillWidth: 150
					readonly property int filterMenuButtonSize: 28
					readonly property int filterIconSize: 16
					readonly property int filterMenuGap: 6
					readonly property int compactLabelGap: 4
					readonly property int compactLabelPadRight: 8
					readonly property real topLeftMargin: window.isMac ? window.macTrafficLightInset : Theme.windowButtonMargin
					readonly property real leftClear: Workspace.readOnly
						? (topLeftMargin + observerBadge.width + capsuleSideClear)
						: (sidebar.width === 0
							? (topLeftMargin + topLeftButtonCount * Theme.buttonHeight + Theme.windowButtonGap + capsuleSideClear)
							: sidebarOpenClear)
					readonly property real rightClear: (window.showWindowControls ? windowControls.width + Theme.windowButtonGap : 0)
						+ themeToggle.width
						+ (switchBackendButton.visible ? switchBackendButton.width + Theme.windowButtonGap : 0)
						+ (notifyButton.visible ? notifyButton.width + Theme.windowButtonGap : 0)
						+ (floatButton.visible ? floatButton.width + Theme.windowButtonGap : 0)
						+ (splitButton.visible ? splitButton.width + Theme.windowButtonGap : 0)
						+ Theme.windowButtonMargin + capsuleSideClear
					readonly property real maxWidth: Math.max(0, area.width - leftClear - rightClear)
					readonly property string activeFilterText: Workspace.splitFilter === "all"
						? qsTr("All")
						: (Workspace.splitFilter === "user"
							? qsTr("User-created")
							: qsTr("By %1").arg(Workspace.splitFilterLabel))
					readonly property real fullNeededWidth: splitFilterRow.implicitWidth + capsulePadding
					readonly property bool compactMode: maxWidth < fullNeededWidth
					readonly property real compactIconWidth: filterMenuButtonSize + capsulePadding
					readonly property real compactLabelNeededWidth: compactIconWidth + compactLabelGap + Math.ceil(compactLabelMetrics.width) + compactLabelPadRight
					readonly property bool compactShowLabel: compactMode && maxWidth >= compactLabelNeededWidth
					readonly property real capsuleWidth: compactMode
						? (compactShowLabel ? compactLabelNeededWidth : compactIconWidth)
						: fullNeededWidth
					readonly property real centeredX: (area.width - capsuleWidth) / 2
					readonly property bool shown: Workspace.splitView && !window.zoomed && maxWidth >= capsuleMinWidth

					function openSplitFilterMenu(anchorItem) {
						const creators = Workspace.splitCreators
						const items = [
							{text: qsTr("All"), action: "all", checked: Workspace.splitFilter === "all"},
							{text: qsTr("User-created"), action: "user", checked: Workspace.splitFilter === "user"}
						]
						for (let i = 0; i < creators.length; ++i)
							items.push({text: qsTr("By %1").arg(creators[i].name), action: creators[i].id, checked: Workspace.splitFilter === creators[i].id})
						splitFilterMenu.entries = items
						const pos = splitFilterCapsule.mapFromItem(anchorItem, 0, anchorItem.height + splitFilterCapsule.filterMenuGap)
						splitFilterMenu.openAt(pos)
					}

					x: Math.max(leftClear, Math.min(centeredX, area.width - rightClear - capsuleWidth))
					y: window.topButtonY
					z: capsuleZ
					width: capsuleWidth
					height: Theme.buttonHeight
					radius: height / 2
					color: Theme.surface
					border.color: Theme.border
					opacity: shown ? 1 : 0
					visible: opacity > 0
					enabled: !dialogs.open && shown
					clip: true

					Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

					TextMetrics {
						id: compactLabelMetrics
						font.pixelSize: Theme.smallFontSize
						text: splitFilterCapsule.activeFilterText
					}

					Row {
						id: splitFilterRow
						anchors.centerIn: parent
						spacing: splitFilterCapsule.capsuleRowSpacing
						visible: !splitFilterCapsule.compactMode

						FilterPill {
							id: filterAllPill
							objectName: "splitFilterAll"
							labelText: qsTr("All")
							active: Workspace.splitFilter === "all"
							onActivated: Workspace.setSplitFilter("all")
						}
						FilterPill {
							id: filterUserPill
							objectName: "splitFilterUser"
							labelText: qsTr("User-created")
							active: Workspace.splitFilter === "user"
							onActivated: Workspace.setSplitFilter("user")
						}
						FilterPill {
							id: filterCreatorPill
							objectName: "splitFilterCreator"
							active: Workspace.splitFilter !== "all" && Workspace.splitFilter !== "user"
							visible: active
							maxPillWidth: splitFilterCapsule.maxCreatorPillWidth
							labelText: qsTr("By %1 ×").arg(Workspace.splitFilterLabel)
							tooltipText: qsTr("Clear creator filter")
							onActivated: Workspace.setSplitFilter("all")
						}
						Item {
							id: filterMoreButton
							objectName: "splitFilterMenuButton"
							visible: Workspace.splitCreators.length > 0
							width: splitFilterCapsule.filterMenuButtonSize
							height: splitFilterCapsule.filterMenuButtonSize

							Rectangle {
								anchors.fill: parent
								radius: height / 2
								color: filterMoreHover.hovered ? Theme.surfaceHover : "transparent"
								Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
							}
							Icon {
								anchors.centerIn: parent
								name: "filter"
								size: splitFilterCapsule.filterIconSize
								color: filterMoreHover.hovered ? Theme.text : Theme.textMuted
							}
							HoverHandler { id: filterMoreHover; cursorShape: Qt.PointingHandCursor }
							TapHandler {
								onTapped: splitFilterCapsule.openSplitFilterMenu(filterMoreButton)
							}
							PlainToolTip {
								visible: filterMoreHover.hovered
								text: qsTr("Filter by creator")
							}
						}
					}

					Item {
						id: compactFilterButton
						objectName: "splitFilterCompactButton"
						anchors.fill: parent
						anchors.margins: splitFilterCapsule.capsulePadding / 2
						visible: splitFilterCapsule.compactMode

						Rectangle {
							anchors.fill: parent
							radius: height / 2
							color: compactFilterHover.hovered ? Theme.surfaceHover : "transparent"
							Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
						}
						Row {
							anchors.centerIn: parent
							spacing: splitFilterCapsule.compactLabelGap
							Icon {
								anchors.verticalCenter: parent.verticalCenter
								name: "filter"
								size: splitFilterCapsule.filterIconSize
								color: Workspace.splitFilter !== "all"
									? Theme.accentText
									: (compactFilterHover.hovered ? Theme.text : Theme.textMuted)
							}
							Text {
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								visible: splitFilterCapsule.compactShowLabel
								text: splitFilterCapsule.activeFilterText
								color: Workspace.splitFilter !== "all" || compactFilterHover.hovered ? Theme.text : Theme.textMuted
								font.pixelSize: Theme.smallFontSize
							}
						}
						HoverHandler { id: compactFilterHover; cursorShape: Qt.PointingHandCursor }
						TapHandler {
							onTapped: splitFilterCapsule.openSplitFilterMenu(compactFilterButton)
						}
						PlainToolTip {
							visible: compactFilterHover.hovered
							text: splitFilterCapsule.compactShowLabel
								? qsTr("Filter split tiles")
								: qsTr("Filter split tiles: %1").arg(splitFilterCapsule.activeFilterText)
						}
					}

					ContextMenu {
						id: splitFilterMenu
						onTriggered: index => {
							const entry = splitFilterMenu.entries[index]
							if (entry)
								Workspace.setSplitFilter(entry.action)
						}
					}
				}
			}
			ToastHost {
				anchors.fill: parent
				active: !Workspace.floatingMode
			}
		}
	}

	// Topbar buttons inside themeTarget so radial/crossfade theme transitions clip them smoothly.
	IconButton {
		id: expand
		objectName: "expandSidebarButton"
		anchors {
			top: parent.top
			left: parent.left
			topMargin: window.topButtonY
			leftMargin: window.isMac ? window.macTrafficLightInset : Theme.windowButtonMargin
		}
		iconName: "sidebar"
		opacity: sidebar.width === 0 ? 1 : 0
		visible: !Workspace.readOnly && opacity > 0
		enabled: !dialogs.open && !Workspace.readOnly
		Accessible.name: qsTr("Show sidebar")
		onClicked: Commands.run(CommandId.sidebar)

		Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
	}

	IconButton {
		id: newSessionButton
		objectName: "newSessionButton"
		anchors {
			top: parent.top
			left: expand.right
			leftMargin: Theme.windowButtonGap
			topMargin: window.topButtonY
		}
		iconName: "plus"
		opacity: expand.opacity
		visible: !Workspace.readOnly && opacity > 0
		enabled: !dialogs.open && !Workspace.readOnly
		Accessible.name: qsTr("New session")
		onClicked: Commands.run(CommandId.newSession)
	}

	WindowControls {
		id: windowControls
		anchors {
			top: parent.top
			right: parent.right
			topMargin: window.topButtonY
			rightMargin: Theme.windowButtonMargin
		}
		visible: window.showWindowControls
		maximized: window.visibility === Window.Maximized || window.visibility === Window.FullScreen
		onMinimizeRequested: window.showMinimized()
		onMaximizeRequested: window.toggleMaximized()
		onCloseRequested: window.close()
	}

	Item {
		id: themeToggleSlot
		width: themeToggle.width
		height: themeToggle.height
		anchors {
			top: parent.top
			right: windowControls.visible ? windowControls.left : parent.right
			topMargin: window.topButtonY
			rightMargin: windowControls.visible ? Theme.windowButtonGap : Theme.windowButtonMargin
		}
	}

	IconButton {
		id: notifyButton
		objectName: "notifyToggleButton"
		anchors {
			top: parent.top
			right: themeToggleSlot.left
			topMargin: window.topButtonY
			rightMargin: Theme.windowButtonGap
		}
		iconName: Workspace.settings.notifyEnabled ? "bell" : "bell-off"
		visible: !Workspace.readOnly
		enabled: !dialogs.open && !Workspace.readOnly
		tooltipText: Workspace.settings.notifyEnabled
			? qsTr("Notifications on (click to mute)")
			: qsTr("Notifications muted (click to enable)")
		Accessible.name: Workspace.settings.notifyEnabled
			? qsTr("Mute notifications")
			: qsTr("Enable notifications")
		onClicked: Workspace.settings.notifyEnabled = !Workspace.settings.notifyEnabled
	}

	IconButton {
		id: floatButton
		objectName: "floatingBallButton"
		anchors {
			top: parent.top
			right: notifyButton.left
			topMargin: window.topButtonY
			rightMargin: Theme.windowButtonGap
		}
		iconName: "float"
		iconColor: Workspace.floatingMode ? Theme.accentText : Theme.textMuted
		visible: !Workspace.readOnly
		enabled: !dialogs.open && !Workspace.readOnly
		tooltipText: qsTr("Floating ball (Ctrl+Shift+F)")
		Accessible.name: qsTr("Floating ball")
		onClicked: Commands.run(CommandId.floating)
	}

	IconButton {
		id: splitButton
		objectName: "splitViewButton"
		anchors {
			top: parent.top
			right: floatButton.left
			topMargin: window.topButtonY
			rightMargin: Theme.windowButtonGap
		}
		iconName: "split"
		iconColor: Workspace.splitView ? Theme.accentText : Theme.textMuted
		visible: !Workspace.readOnly
		enabled: !dialogs.open && !Workspace.readOnly
		Accessible.name: qsTr("Split view")
		onClicked: Commands.run(CommandId.watch)
	}

	Rectangle {
		id: observerBadge
		objectName: "observerBadge"
		anchors {
			top: parent.top
			left: parent.left
			topMargin: window.topButtonY
			leftMargin: window.isMac ? window.macTrafficLightInset : Theme.windowButtonMargin
		}
		visible: Workspace.readOnly
		height: Theme.buttonHeight
		width: observerRow.implicitWidth + 20
		radius: height / 2
		color: Theme.surface
		border.color: Theme.border
		border.width: 1

		Row {
			id: observerRow
			anchors.centerIn: parent
			spacing: 6

			Icon {
				anchors.verticalCenter: parent.verticalCenter
				name: "eye"
				size: 16
				color: Theme.info
			}
			Text {
				textFormat: Text.PlainText
				anchors.verticalCenter: parent.verticalCenter
				text: qsTr("Observer")
				color: Theme.text
				font.pixelSize: Theme.smallFontSize
			}
		}
	}

	IconButton {
		id: switchBackendButton
		objectName: "switchBackendButton"
		anchors {
			top: parent.top
			right: themeToggleSlot.left
			topMargin: window.topButtonY
			rightMargin: Theme.windowButtonGap
		}
		iconName: "external-link"
		iconSize: 20
		visible: Workspace.readOnly
		enabled: !dialogs.open && Workspace.readOnly
		tooltipText: qsTr("Switch backend")
		Accessible.name: qsTr("Switch backend")
		onClicked: Commands.run(CommandId.backend)
	}

	IconButton {
		id: leaveZoomButton
		anchors {
			top: parent.top
			right: Workspace.readOnly ? switchBackendButton.left : splitButton.left
			topMargin: window.topButtonY
			rightMargin: Theme.windowButtonGap
		}
		iconName: "tile-collapse"
		opacity: window.zoomed ? 1 : 0
		visible: opacity > 0
		enabled: !dialogs.open
		Accessible.name: qsTr("Leave zoom")
		onClicked: Workspace.unzoom()

		Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
	}
	}

	Crossfade {
		id: themeFade
	}

	// Above themeFade so the sun/moon morph stays visible at the center of the radial reveal.
	ThemeToggle {
		id: themeToggle
		x: themeToggleSlot.x
		y: themeToggleSlot.y
		enabled: !dialogs.open
		holdLightSurface: themeFade.holdingLightToggle
		onClicked: {
			window.radialThemePending = true
			Workspace.requestTheme(Theme.dark ? ThemeName.light : ThemeName.dark)
		}
	}
	DialogHost {
		id: dialogs
		anchors.fill: parent
		active: !Workspace.floatingMode
		onQuitWindowConfirmed: {
			window.allowDirtyWindowClose = true
			window.close()
		}
	}
	}

	WindowResizeHandles {
		anchors.fill: parent
		active: !window.isMac && window.visibility === Window.Windowed
		onResizeRequested: edges => window.startSystemResize(edges)
	}

	Rectangle {
		anchors.fill: parent
		color: "transparent"
		border.width: 1
		border.color: Theme.border
		visible: window.windowBorderShown
	}

	FloatingBallWindow {
		id: floatingBall
		enabled: !Workspace.readOnly
		visible: !Workspace.readOnly
		onQuitConfirmed: window.allowDirtyWindowClose = true
	}
}
