pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls
import RefGui

// Built-in updater dialog: status topbar, left release catalog, and right RichContent release notes.
FocusScope {
	id: dialog
	objectName: "updateDialog"

	readonly property var status: Workspace.updateStatus
	readonly property bool open: Workspace.dialog !== ""
	readonly property bool autoOpened: Boolean(Workspace.dialogArgs.autoOpened)
	readonly property string updatedFromVersion: String(Workspace.dialogArgs.fromVersion ?? "")
	readonly property string currentVersionLabel: {
		const v = String(status.currentVersion ?? "")
		if (v !== "")
			return v
		if (Workspace.backendVersion !== "")
			return Workspace.backendVersion
		return Qt.application.version
	}
	readonly property string releaseTarget: String(status.releaseTarget ?? "")
	readonly property string latestVersion: String(status.latestVersion ?? "")
	readonly property string latestTag: String(status.latestTag ?? "")
	readonly property string latestUrl: String(status.latestUrl ?? "")
	readonly property string topGithubUrl: latestUrl !== "" ? latestUrl : "https://github.com/GDNDZZK/ref/releases"
	readonly property string phase: String(status.phase ?? "idle")
	readonly property string cannotApplyReason: String(status.cannotApplyReason ?? "")
	readonly property string statusError: String(status.error ?? "")
	readonly property real downloadedBytes: Number(status.downloadedBytes ?? 0)
	readonly property real totalBytes: status.totalBytes !== undefined && status.totalBytes !== null ? Number(status.totalBytes) : 0
	readonly property real checkedAt: status.checkedAt !== undefined && status.checkedAt !== null ? Number(status.checkedAt) : 0
	readonly property bool isTransferPhase: phase === "downloading"
		|| phase === "verifying"
		|| phase === "extracting"
		|| phase === "applying"
	readonly property bool isChecking: Workspace.updateChecking
	readonly property real progressRatio: totalBytes > 0 ? Math.max(0, Math.min(1, downloadedBytes / totalBytes)) : -1

	property bool entered: false
	property string selectedTag: ""
	property bool resetSelectionPending: true

	onSelectedTagChanged: {
		rightFlickable.contentY = 0
		if (selectedTag !== "")
			Workspace.loadReleaseNotes(selectedTag)
	}

	readonly property var selectedRelease: {
		if (selectedTag === "")
			return null
		const list = Workspace.releases
		for (let i = 0; i < list.length; ++i) {
			if (String(list[i].tag ?? "") === selectedTag)
				return list[i]
		}
		return null
	}
	readonly property bool isDetailLoading: selectedTag !== ""
		&& Workspace.loadingReleaseDetail
		&& Workspace.releaseDetailTag === selectedTag
	readonly property string detailErrorText: selectedTag !== "" && Workspace.releaseDetailTag === selectedTag
		? Workspace.releaseDetailError
		: ""
	readonly property bool hasMatchingDetail: selectedTag !== ""
		&& Workspace.releaseDetailTag === selectedTag
		&& !Workspace.loadingReleaseDetail
		&& Workspace.releaseDetailError === ""
		&& String(Workspace.selectedReleaseDetail.tag ?? "") !== ""
	readonly property var detailSource: hasMatchingDetail ? Workspace.selectedReleaseDetail : selectedRelease
	readonly property string selectedReleaseTag: detailSource ? String(detailSource.tag ?? "") : ""
	readonly property string selectedReleaseTitle: {
		if (!detailSource)
			return ""
		const name = String(detailSource.name ?? "").trim()
		return name !== "" ? name : selectedReleaseTag
	}
	readonly property string selectedReleaseDate: detailSource ? formatPublishedTimestamp(detailSource.publishedAt) : ""
	readonly property string selectedReleaseUrl: detailSource ? String(detailSource.htmlUrl ?? "") : ""
	readonly property bool selectedReleaseIsCurrent: detailSource ? Boolean(detailSource.isCurrent) : false
	readonly property bool selectedReleasePrerelease: detailSource ? Boolean(detailSource.prerelease) : false
	readonly property string selectedReleaseBody: {
		if (!hasMatchingDetail)
			return ""
		const raw = String(Workspace.selectedReleaseDetail.body ?? "")
		return raw.trim() !== "" ? raw : qsTr("No release notes provided.")
	}
	readonly property var selectedReleaseSegments: hasMatchingDetail ? Workspace.parseRichContent(selectedReleaseBody) : []
	function close() {
		Workspace.closeDialog()
	}

	function formatBytes(bytes) {
		if (bytes < 1024)
			return Math.round(bytes) + " B"
		if (bytes < 1024 * 1024)
			return (bytes / 1024).toFixed(1) + " KB"
		return (bytes / (1024 * 1024)).toFixed(1) + " MB"
	}

	function formatPublishedRelative(raw, nowTick) {
		void nowTick
		const text = String(raw ?? "").trim()
		if (text === "")
			return ""
		const publishedMs = Date.parse(text)
		if (!isFinite(publishedMs))
			return text
		return Format.relativeTime(publishedMs)
	}

	function formatPublishedTimestamp(raw) {
		const text = String(raw ?? "").trim()
		if (text === "")
			return ""
		const dateOnly = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text)
		if (dateOnly) {
			const localDate = new Date(Number(dateOnly[1]), Number(dateOnly[2]) - 1, Number(dateOnly[3]))
			if (!isFinite(localDate.getTime()))
				return text
			return Format.fullDate(localDate.getTime())
		}
		const publishedMs = Date.parse(text)
		if (!isFinite(publishedMs))
			return text
		return Format.fullDateTime(publishedMs)
	}

	function phaseLabel(currentPhase) {
		switch (currentPhase) {
		case "checking":
			return qsTr("Checking for updates…")
		case "downloading":
			return qsTr("Downloading update…")
		case "verifying":
			return qsTr("Verifying checksum…")
		case "extracting":
			return qsTr("Extracting archive…")
		case "applying":
			return qsTr("Applying update and restarting…")
		default:
			return qsTr("Updating…")
		}
	}

	function selectRelease(tag) {
		const next = String(tag ?? "")
		if (next === "")
			return
		resetSelectionPending = false
		if (selectedTag !== next)
			selectedTag = next
	}

	function syncCatalogModel() {
		const list = Workspace.releases
		const query = catalogSearchInput.text.trim().toLowerCase()
		catalogModel.clear()
		for (let i = 0; i < list.length; ++i) {
			const item = list[i]
			const itemTag = String(item.tag ?? "")
			const itemName = String(item.name ?? "")
			if (query !== ""
				&& itemTag.toLowerCase().indexOf(query) < 0
				&& itemName.toLowerCase().indexOf(query) < 0)
				continue
			catalogModel.append({
				tag: itemTag,
				name: itemName,
				publishedAt: String(item.publishedAt ?? ""),
				isCurrent: Boolean(item.isCurrent),
				prerelease: Boolean(item.prerelease),
				isLatest: i === 0
			})
		}
		if (catalogModel.count > 0)
			catalogList.positionViewAtBeginning()
		else
			catalogList.contentY = 0
	}

	function syncSelectedRelease() {
		const list = Workspace.releases
		if (list.length === 0) {
			selectedTag = ""
			resetSelectionPending = true
			return
		}
		if (!resetSelectionPending && selectedTag !== "") {
			for (let i = 0; i < list.length; ++i) {
				if (String(list[i].tag ?? "") === selectedTag)
					return
			}
		}
		let chosen = ""
		for (let i = 0; i < list.length; ++i) {
			if (Boolean(list[i].isCurrent)) {
				chosen = String(list[i].tag ?? "")
				break
			}
		}
		if (chosen === "")
			chosen = String(list[0].tag ?? "")
		selectedTag = chosen
		resetSelectionPending = false
	}

	anchors.fill: parent
	focus: true

	Component.onCompleted: {
		entered = true
		forceActiveFocus()
		Workspace.prepareUpdateDialog()
		resetSelectionPending = true
		if (Workspace.connectionState === "connected")
			Workspace.loadReleases(false)
		syncCatalogModel()
		syncSelectedRelease()
	}

	Keys.onEscapePressed: dialog.close()

	// Click outside the panel closes the dialog.
	TapHandler {
		gesturePolicy: TapHandler.ReleaseWithinBounds
		onTapped: dialog.close()
	}

	Ticker {
		id: clockTicker
		interval: 30000
		running: dialog.visible
	}

	ListModel { id: catalogModel }

	Connections {
		target: Workspace
		function onReleasesChanged() {
			dialog.syncCatalogModel()
			dialog.syncSelectedRelease()
		}
		function onConnectionChanged() {
			if (Workspace.connectionState === "connected" && Workspace.releases.length === 0 && !Workspace.releasesLoading && Workspace.releasesError === "")
				Workspace.loadReleases(false)
		}
	}

	Rectangle {
		id: panel
		objectName: "updateDialogPanel"

		readonly property bool shown: dialog.entered && dialog.open
		property real dropOffset: shown ? 0 : Motion.dialogDrop

		width: Math.min(Theme.configDialogWidth, dialog.width - 2 * Theme.overlayEdgeMargin)
		height: Math.min(Math.round(dialog.height * 0.84), Math.max(460, dialog.height - 2 * Theme.overlayEdgeMargin))
		x: Math.round((dialog.width - width) / 2)
		y: Math.max(Theme.overlayEdgeMargin, Math.round((dialog.height - height) / 2 - dropOffset))
		radius: Theme.radiusLarge
		color: Theme.surface
		border.color: Theme.border
		clip: true
		opacity: shown ? 1 : 0
		scale: shown ? 1 : Motion.popScale

		Behavior on dropOffset { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
		Behavior on opacity { NumberAnimation { duration: panel.shown ? Motion.standard : Motion.quick; easing.type: Motion.ease } }
		Behavior on scale { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

		// Swallows clicks inside the panel so the outer scrim TapHandler does not close it.
		TapHandler { gesturePolicy: TapHandler.ReleaseWithinBounds }

		// ---- Header + Top Status Bar + Progress / Notices ----
		Column {
			id: topChrome
			width: parent.width
			spacing: 0

			// Title row
			Item {
				width: parent.width
				height: Theme.dialogHeaderHeight

				Row {
					id: titleRow
					anchors { left: parent.left; leftMargin: Theme.dialogPadding; right: headerCloseButton.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
					spacing: 10

					Text {
						id: titleText
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: qsTr("Updates & Release Notes")
						color: Theme.text
						font { pixelSize: Theme.fontSize + 1; bold: true }
						elide: Text.ElideRight
						width: Math.min(implicitWidth, titleRow.width)
					}

					Rectangle {
						id: updatedBanner
						objectName: "updateJustUpdatedBanner"
						visible: dialog.autoOpened && dialog.updatedFromVersion !== ""
						anchors.verticalCenter: parent.verticalCenter
						height: 22
						radius: 11
						color: Theme.diffAddedBackground
						border.color: Theme.success
						width: Math.min(updatedBannerText.implicitWidth + 37, Math.max(0, titleRow.width - titleText.width - titleRow.spacing))
						clip: true

						Row {
							id: updatedBannerRow
							anchors { left: parent.left; right: parent.right; leftMargin: 8; rightMargin: 8; verticalCenter: parent.verticalCenter }
							spacing: 5

							Icon {
								anchors.verticalCenter: parent.verticalCenter
								name: "check"
								size: 16
								color: Theme.successText
							}

							Text {
								id: updatedBannerText
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								text: qsTr("Updated from %1 to %2").arg(dialog.updatedFromVersion).arg(dialog.currentVersionLabel)
								color: Theme.successText
								font { pixelSize: Theme.microFontSize; bold: true }
								elide: Text.ElideRight
								width: Math.min(implicitWidth, Math.max(0, updatedBanner.width - 37))
							}
						}
					}
				}

				IconButton {
					id: headerCloseButton
					anchors { right: parent.right; rightMargin: 14; verticalCenter: parent.verticalCenter }
					buttonSize: 28
					iconName: "close"
					Accessible.name: qsTr("Close")
					onClicked: dialog.close()
				}
			}

			Rectangle { width: parent.width; height: 1; color: Theme.border }

			// Status bar + banners
			Column {
				id: statusSection
				objectName: "updateStatusCard"
				width: parent.width
				leftPadding: Theme.dialogPadding
				rightPadding: Theme.dialogPadding
				topPadding: 10
				bottomPadding: 12
				spacing: 8

				// Main status row: current version + subtitle on left, actions on right.
				Item {
					width: parent.width - 2 * Theme.dialogPadding
					height: Math.max(versionInfoCol.implicitHeight, statusButtonsRow.implicitHeight)

					Column {
						id: versionInfoCol
						anchors { left: parent.left; right: statusButtonsRow.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
						spacing: 3

						Row {
							width: parent.width
							spacing: 8
							clip: true

							Text {
								objectName: "updateCurrentVersionText"
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								text: dialog.currentVersionLabel !== ""
									? qsTr("Current version: %1").arg(dialog.currentVersionLabel)
									: qsTr("Current version: unknown")
								color: Theme.text
								font { family: Theme.monoFamily; pixelSize: Theme.secondaryFontSize; bold: true }
							}

							Rectangle {
								visible: dialog.releaseTarget !== ""
								anchors.verticalCenter: parent.verticalCenter
								width: targetLabel.implicitWidth + 10
								height: 18
								radius: Theme.radiusSmall
								color: Theme.codeBackground
								border.color: Theme.border

								Text {
									id: targetLabel
									textFormat: Text.PlainText
									anchors.centerIn: parent
									text: dialog.releaseTarget
									color: Theme.textMuted
									font { family: Theme.monoFamily; pixelSize: Theme.microFontSize }
								}
							}
						}

						Text {
							objectName: "updateStatusSubtitle"
							textFormat: Text.PlainText
							width: parent.width
							text: {
								if (dialog.isChecking)
									return qsTr("Checking for updates…")
								if (dialog.isTransferPhase)
									return dialog.phaseLabel(dialog.phase)
								if (Workspace.hasUpdate && dialog.latestVersion !== "")
									return qsTr("Update available: %1").arg(dialog.latestVersion)
								if (dialog.latestVersion !== "" || dialog.checkedAt > 0)
									return qsTr("You are up to date")
								return qsTr("Check for updates to see the latest release")
							}
							color: Workspace.hasUpdate ? Theme.accentText : ((dialog.latestVersion !== "" || dialog.checkedAt > 0) && !dialog.isChecking && !dialog.isTransferPhase ? Theme.successText : Theme.textMuted)
							font.pixelSize: Theme.smallFontSize
							wrapMode: Text.Wrap
						}

						Text {
							textFormat: Text.PlainText
							visible: dialog.checkedAt > 0
							width: parent.width
							text: qsTr("Last checked %1").arg(Format.relativeTime(dialog.checkedAt))
							color: Theme.textMuted
							font.pixelSize: Theme.microFontSize
						}
					}

					Row {
						id: statusButtonsRow
						anchors { right: parent.right; verticalCenter: parent.verticalCenter }
						spacing: 8

						DialogButton {
							objectName: "updateCheckButton"
							small: true
							text: dialog.isChecking ? qsTr("Checking…") : qsTr("Check for updates")
							enabled: Workspace.connectionState === "connected" && !Workspace.updateBusy
							onClicked: Workspace.checkForUpdatesWithPrerelease(true, Workspace.releasesIncludePrerelease)
						}

						DialogButton {
							objectName: "updateViewGithubButton"
							small: true
							text: qsTr("View on GitHub")
							onClicked: Links.open(dialog.topGithubUrl)
						}

						DialogButton {
							objectName: "updateApplyButton"
							visible: Workspace.hasUpdate && Workspace.canApplyUpdate
							small: true
							kind: DialogButton.Primary
							text: dialog.isTransferPhase ? dialog.phaseLabel(dialog.phase) : qsTr("Update now")
							enabled: Workspace.connectionState === "connected" && !Workspace.updateBusy
							onClicked: Workspace.applyUpdate(dialog.latestTag)
						}
					}
				}

				// Download / install progress indicator.
				Column {
					id: progressSection
					objectName: "updateProgressSection"
					visible: dialog.isTransferPhase
					width: parent.width - 2 * Theme.dialogPadding
					spacing: 6

					Item {
						width: parent.width
						height: Math.max(phaseText.implicitHeight, byteText.implicitHeight)

						Text {
							id: phaseText
							textFormat: Text.PlainText
							anchors { left: parent.left; right: byteText.visible ? byteText.left : parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
							text: dialog.phaseLabel(dialog.phase)
							color: Theme.text
							font.pixelSize: Theme.smallFontSize
							elide: Text.ElideRight
						}

						Text {
							id: byteText
							textFormat: Text.PlainText
							anchors { right: parent.right; verticalCenter: parent.verticalCenter }
							visible: dialog.downloadedBytes > 0 || dialog.totalBytes > 0
							text: dialog.totalBytes > 0
								? qsTr("%1 / %2").arg(dialog.formatBytes(dialog.downloadedBytes)).arg(dialog.formatBytes(dialog.totalBytes))
								: dialog.formatBytes(dialog.downloadedBytes)
							color: Theme.textMuted
							font { family: Theme.monoFamily; pixelSize: Theme.smallFontSize }
						}
					}

					Rectangle {
						id: progressTrack
						width: parent.width
						height: 6
						radius: 3
						color: Theme.codeBackground
						border.color: Theme.border
						clip: true

						Rectangle {
							id: progressFill
							height: parent.height
							radius: 3
							color: Theme.accent
							width: dialog.progressRatio >= 0
								? Math.round(parent.width * dialog.progressRatio)
								: Math.round(parent.width * 0.35)
							x: dialog.progressRatio >= 0 ? 0 : indeterminateOffset

							property real indeterminateOffset: 0

							SequentialAnimation on indeterminateOffset {
								running: progressSection.visible && dialog.progressRatio < 0
								loops: Animation.Infinite
								NumberAnimation { from: -progressTrack.width * 0.35; to: progressTrack.width; duration: 1100; easing.type: Easing.InOutQuad }
							}

							Behavior on width {
								enabled: dialog.progressRatio >= 0
								NumberAnimation { duration: Motion.quick; easing.type: Motion.ease }
							}
						}
					}
				}

				// Dev build / non-applicable update notice (hidden when already up to date on a release build).
				Rectangle {
					id: cannotApplyNotice
					objectName: "updateCannotApplyNotice"
					visible: !Workspace.canApplyUpdate && dialog.cannotApplyReason !== "" && (Workspace.hasUpdate || !Boolean(dialog.status.isReleaseBuild))
					width: parent.width - 2 * Theme.dialogPadding
					height: visible ? Math.max(cannotApplyText.implicitHeight, openReleasesButton.implicitHeight) + 16 : 0
					radius: Theme.radiusSmall
					color: Theme.warningSurface
					border.color: Theme.warningBorder

					Icon {
						id: cannotApplyIcon
						x: 10
						anchors.verticalCenter: parent.verticalCenter
						name: "info"
						size: 16
						color: Theme.warningText
					}

					Text {
						id: cannotApplyText
						textFormat: Text.PlainText
						anchors {
							left: cannotApplyIcon.right
							leftMargin: 8
							right: openReleasesButton.left
							rightMargin: 8
							verticalCenter: parent.verticalCenter
						}
						text: dialog.cannotApplyReason
						color: Theme.warningText
						font.pixelSize: Theme.smallFontSize
						wrapMode: Text.Wrap
					}

					TextButton {
						id: openReleasesButton
						objectName: "updateOpenGithubReleasesButton"
						anchors { right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
						text: qsTr("GitHub Releases")
						onClicked: Links.open(dialog.topGithubUrl)
					}
				}

				// Error notice from status.
				Rectangle {
					id: statusErrorNotice
					objectName: "updateErrorNotice"
					visible: dialog.statusError !== ""
					width: parent.width - 2 * Theme.dialogPadding
					height: visible ? statusErrorText.implicitHeight + 16 : 0
					radius: Theme.radiusSmall
					color: Theme.errorSurface
					border.color: Theme.errorBorder

					Icon {
						id: statusErrorIcon
						x: 10
						anchors.verticalCenter: parent.verticalCenter
						name: "error"
						size: 16
						color: Theme.dangerText
					}

					Text {
						id: statusErrorText
						textFormat: Text.PlainText
						anchors { left: statusErrorIcon.right; leftMargin: 8; right: parent.right; rightMargin: 10; verticalCenter: parent.verticalCenter }
						text: dialog.statusError
						color: Theme.dangerText
						font.pixelSize: Theme.smallFontSize
						wrapMode: Text.Wrap
					}
				}
			}

			Rectangle { width: parent.width; height: 1; color: Theme.border }
		}

		// ---- Master-Detail Split Body ----
		Item {
			id: mainWorkspace
			anchors {
				top: topChrome.bottom
				left: parent.left
				right: parent.right
				bottom: bottomChrome.top
			}

			// Left Column: Prerelease toggle + search filter + full lightweight version catalog.
			Rectangle {
				id: leftPane
				anchors { left: parent.left; top: parent.top; bottom: parent.bottom }
				width: 230
				color: Theme.surface

				Item {
					id: catalogToolbar
					anchors { top: parent.top; left: parent.left; right: parent.right }
					height: 40

					Text {
						textFormat: Text.PlainText
						anchors { left: parent.left; leftMargin: 12; right: prereleaseSwitch.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
						text: qsTr("Show prereleases")
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
						elide: Text.ElideRight
					}

					Switch {
						id: prereleaseSwitch
						objectName: "updatePrereleaseSwitch"
						anchors { right: parent.right; rightMargin: 12; verticalCenter: parent.verticalCenter }
						accessibleName: qsTr("Show prereleases")
						checked: Workspace.releasesIncludePrerelease
						enabled: Workspace.connectionState === "connected" && !Workspace.releasesLoading
						onToggled: val => {
							dialog.resetSelectionPending = true
							Workspace.setReleasesIncludePrerelease(val)
						}
					}
				}

				Rectangle {
					id: catalogToolbarDivider
					anchors { top: catalogToolbar.bottom; left: parent.left; right: parent.right }
					height: 1
					color: Theme.border
				}

				Item {
					id: catalogSearchRow
					anchors { top: catalogToolbarDivider.bottom; left: parent.left; right: parent.right }
					height: 42

					Rectangle {
						anchors { fill: parent; leftMargin: 10; rightMargin: 10; topMargin: 6; bottomMargin: 6 }
						radius: 15
						color: Theme.background
						border.color: catalogSearchInput.activeFocus ? Theme.accentText : Theme.border

						Behavior on border.color { ColorAnimation { duration: Motion.standard; easing.type: Motion.ease } }

						Icon {
							x: 10
							anchors.verticalCenter: parent.verticalCenter
							name: "search"
							size: 16
							color: Theme.textMuted
						}

						TextInput {
							id: catalogSearchInput
							objectName: "updateCatalogSearchInput"
							anchors {
								left: parent.left
								leftMargin: 30
								right: catalogSearchClear.visible ? catalogSearchClear.left : parent.right
								rightMargin: catalogSearchClear.visible ? 4 : 10
								verticalCenter: parent.verticalCenter
							}
							color: Theme.text
							selectionColor: Theme.selection
							selectedTextColor: Theme.text
							font.pixelSize: Theme.smallFontSize
							clip: true
							Accessible.name: qsTr("Filter releases")
							onTextChanged: dialog.syncCatalogModel()

							PlaceholderText {
								anchors.fill: parent
								textInput: catalogSearchInput
								text: qsTr("Filter releases")
								font.pixelSize: Theme.smallFontSize
							}
						}

						IconButton {
							id: catalogSearchClear
							objectName: "updateCatalogSearchClear"
							anchors { right: parent.right; rightMargin: 4; verticalCenter: parent.verticalCenter }
							buttonSize: 20
							iconName: "close"
							iconSize: 14
							opacity: catalogSearchInput.text !== "" ? 1 : 0
							visible: opacity > 0
							Accessible.name: qsTr("Clear search")
							onClicked: {
								catalogSearchInput.text = ""
								catalogSearchInput.forceActiveFocus()
							}

							Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
						}
					}
				}

				Rectangle {
					id: catalogSearchDivider
					anchors { top: catalogSearchRow.bottom; left: parent.left; right: parent.right }
					height: 1
					color: Theme.border
				}

				// Catalog error banner when initial load fails with empty list.
				Rectangle {
					objectName: "updateReleasesErrorNotice"
					visible: Workspace.releasesError !== "" && Workspace.releases.length === 0
					anchors { top: catalogSearchDivider.bottom; left: parent.left; right: parent.right; margins: 10 }
					height: visible ? releasesEmptyErrorCol.implicitHeight + 16 : 0
					radius: Theme.radiusSmall
					color: Theme.errorSurface
					border.color: Theme.errorBorder

					Column {
						id: releasesEmptyErrorCol
						anchors { left: parent.left; right: parent.right; top: parent.top; margins: 8 }
						spacing: 8
						Text {
							textFormat: Text.PlainText
							width: parent.width
							text: Workspace.releasesError
							color: Theme.dangerText
							font.pixelSize: Theme.smallFontSize
							wrapMode: Text.Wrap
						}
						DialogButton {
							small: true
							text: qsTr("Retry")
							onClicked: {
								dialog.resetSelectionPending = true
								Workspace.loadReleases(true)
							}
						}
					}
				}
				// Empty / loading / no-match placeholder inside catalog.
				Text {
					textFormat: Text.PlainText
					visible: catalogModel.count === 0 && Workspace.releasesError === ""
					anchors { top: catalogSearchDivider.bottom; left: parent.left; right: parent.right; topMargin: 24; leftMargin: 12; rightMargin: 12 }
					horizontalAlignment: Text.AlignHCenter
					text: Workspace.releases.length === 0
						? (Workspace.releasesLoading ? qsTr("Loading releases…") : qsTr("No releases found"))
						: qsTr("No matching releases")
					color: Theme.textMuted
					font.pixelSize: Theme.smallFontSize
					wrapMode: Text.Wrap
				}
				ListView {
					id: catalogList
					objectName: "updateCatalogList"
					anchors {
						top: catalogSearchDivider.bottom
						left: parent.left
						right: parent.right
						bottom: parent.bottom
					}
					visible: catalogModel.count > 0
					model: catalogModel
					spacing: 4
					topMargin: 8
					bottomMargin: 8
					boundsBehavior: Flickable.StopAtBounds
					clip: true
					ScrollBar.vertical: ThemedScrollBar { scrollActive: catalogSmoothScroller.active }
					SmoothScroller {
						id: catalogSmoothScroller
						parent: catalogList
						target: catalogList
					}
					delegate: Item {
						id: catalogItem
						required property string tag
						required property string publishedAt
						required property bool isCurrent
						required property bool prerelease
						required property bool isLatest
						readonly property string publishedText: dialog.formatPublishedRelative(publishedAt, clockTicker.now)
						readonly property bool active: tag !== "" && tag === dialog.selectedTag
						objectName: "releaseCatalogItem_" + tag
						width: catalogList.width
						height: itemCard.height

						Rectangle {
							id: itemCard
							x: 8
							width: Math.max(0, catalogItem.width - 16)
							height: itemCol.implicitHeight + 16
							radius: Theme.radiusSmall + 2
							color: catalogItem.active ? Theme.userBubble : (itemHover.hovered ? Theme.surfaceHover : "transparent")
							border.width: catalogItem.active ? 1 : 0
							border.color: Theme.userBubbleBorder

							Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

							Column {
								id: itemCol
								anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; leftMargin: 10; rightMargin: 10 }
								spacing: 5

								Item {
									width: parent.width
									height: Math.max(itemTagText.implicitHeight, itemDateText.implicitHeight)

									Text {
										id: itemTagText
										textFormat: Text.PlainText
										anchors {
											left: parent.left
											right: itemDateText.visible ? itemDateText.left : parent.right
											rightMargin: 6
											verticalCenter: parent.verticalCenter
										}
										text: catalogItem.tag
										color: catalogItem.active ? Theme.accentText : Theme.text
										font { family: Theme.monoFamily; pixelSize: Theme.smallFontSize; bold: true }
										elide: Text.ElideRight
									}

									Text {
										id: itemDateText
										objectName: "releaseCatalogDateText"
										textFormat: Text.PlainText
										visible: catalogItem.publishedText !== ""
										anchors { right: parent.right; verticalCenter: parent.verticalCenter }
										text: catalogItem.publishedText
										color: Theme.textMuted
										font.pixelSize: Theme.microFontSize
									}
								}

								Flow {
									width: parent.width
									spacing: 4

									Rectangle {
										visible: catalogItem.isCurrent
										width: pillCurrentText.implicitWidth + 10
										height: 18
										radius: Theme.radiusSmall
										color: Theme.diffAddedBackground
										border.color: Theme.success

										Text {
											id: pillCurrentText
											textFormat: Text.PlainText
											anchors.centerIn: parent
											text: qsTr("Current")
											color: Theme.successText
											font.pixelSize: Theme.microFontSize
										}
									}

									Rectangle {
										objectName: "releaseCatalogPillLatest"
										visible: catalogItem.isLatest
										width: pillLatestText.implicitWidth + 10
										height: 18
										radius: Theme.radiusSmall
										color: Theme.codeBackground
										border.color: Theme.accent

										Text {
											id: pillLatestText
											textFormat: Text.PlainText
											anchors.centerIn: parent
											text: qsTr("Latest")
											color: Theme.accentText
											font.pixelSize: Theme.microFontSize
										}
									}

									Rectangle {
										objectName: "releaseCatalogPillPrerelease"
										visible: catalogItem.prerelease
										width: pillPreText.implicitWidth + 10
										height: 18
										radius: Theme.radiusSmall
										color: Theme.warningSurface
										border.color: Theme.warningBorder

										Text {
											id: pillPreText
											textFormat: Text.PlainText
											anchors.centerIn: parent
											text: qsTr("Pre-release")
											color: Theme.warningText
											font.pixelSize: Theme.microFontSize
										}
									}

									Rectangle {
										objectName: "releaseCatalogPillStable"
										visible: !catalogItem.prerelease
										width: pillStableText.implicitWidth + 10
										height: 18
										radius: Theme.radiusSmall
										color: Theme.codeBackground
										border.color: Theme.border

										Text {
											id: pillStableText
											textFormat: Text.PlainText
											anchors.centerIn: parent
											text: qsTr("Stable")
											color: Theme.textMuted
											font.pixelSize: Theme.microFontSize
										}
									}
								}
							}

							HoverHandler {
								id: itemHover
								cursorShape: Qt.PointingHandCursor
							}
							TapHandler {
								onTapped: dialog.selectRelease(catalogItem.tag)
							}
						}
					}
				}
			}

			// Vertical divider between left catalog and right release notes.
			Rectangle {
				id: splitDivider
				anchors { left: leftPane.right; top: parent.top; bottom: parent.bottom }
				width: 1
				color: Theme.border
			}

			// Right Column: Selected release header + scrollable RichContent release notes.
			Rectangle {
				id: rightPane
				anchors { left: splitDivider.right; right: parent.right; top: parent.top; bottom: parent.bottom }
				color: Theme.background

				Item {
					id: detailHeader
					objectName: "updateSelectedHeader"
					visible: dialog.selectedRelease !== null
					anchors { top: parent.top; left: parent.left; right: parent.right }
					height: visible ? Math.max(detailTitleCol.implicitHeight, openSelectedGithubBtn.implicitHeight) + 24 : 0

					Column {
						id: detailTitleCol
						anchors {
							left: parent.left
							leftMargin: 16
							right: openSelectedGithubBtn.visible ? openSelectedGithubBtn.left : parent.right
							rightMargin: 12
							verticalCenter: parent.verticalCenter
						}
						spacing: 4

						Text {
							objectName: "updateSelectedTitle"
							textFormat: Text.PlainText
							width: parent.width
							text: dialog.selectedReleaseTitle
							color: Theme.text
							font { pixelSize: Theme.fontSize + 1; bold: true }
							elide: Text.ElideRight
						}

						Row {
							width: parent.width
							spacing: 6
							clip: true

							Rectangle {
								visible: dialog.selectedReleaseTag !== "" && dialog.selectedReleaseTag !== dialog.selectedReleaseTitle
								anchors.verticalCenter: parent.verticalCenter
								width: detailTagText.implicitWidth + 10
								height: 18
								radius: Theme.radiusSmall
								color: Theme.codeBackground
								border.color: Theme.border

								Text {
									id: detailTagText
									textFormat: Text.PlainText
									anchors.centerIn: parent
									text: dialog.selectedReleaseTag
									color: Theme.textMuted
									font { family: Theme.monoFamily; pixelSize: Theme.microFontSize }
								}
							}

							Text {
								objectName: "updateSelectedDateText"
								textFormat: Text.PlainText
								visible: dialog.selectedReleaseDate !== ""
								anchors.verticalCenter: parent.verticalCenter
								text: dialog.selectedReleaseDate
								color: Theme.textMuted
								font.pixelSize: Theme.smallFontSize
							}

							Rectangle {
								visible: dialog.selectedReleaseIsCurrent
								anchors.verticalCenter: parent.verticalCenter
								width: detailCurrentPillText.implicitWidth + 10
								height: 18
								radius: Theme.radiusSmall
								color: Theme.diffAddedBackground
								border.color: Theme.success

								Text {
									id: detailCurrentPillText
									textFormat: Text.PlainText
									anchors.centerIn: parent
									text: qsTr("Current")
									color: Theme.successText
									font.pixelSize: Theme.microFontSize
								}
							}

							Rectangle {
								visible: dialog.selectedReleasePrerelease
								anchors.verticalCenter: parent.verticalCenter
								width: detailPrePillText.implicitWidth + 10
								height: 18
								radius: Theme.radiusSmall
								color: Theme.warningSurface
								border.color: Theme.warningBorder

								Text {
									id: detailPrePillText
									textFormat: Text.PlainText
									anchors.centerIn: parent
									text: qsTr("Pre-release")
									color: Theme.warningText
									font.pixelSize: Theme.microFontSize
								}
							}

							Rectangle {
								objectName: "updateSelectedStablePill"
								visible: dialog.selectedRelease !== null && !dialog.selectedReleasePrerelease
								anchors.verticalCenter: parent.verticalCenter
								width: detailStablePillText.implicitWidth + 10
								height: 18
								radius: Theme.radiusSmall
								color: Theme.codeBackground
								border.color: Theme.border

								Text {
									id: detailStablePillText
									textFormat: Text.PlainText
									anchors.centerIn: parent
									text: qsTr("Stable")
									color: Theme.textMuted
									font.pixelSize: Theme.microFontSize
								}
							}
						}
					}

					TextButton {
						id: openSelectedGithubBtn
						objectName: "updateSelectedGithubLink"
						visible: dialog.selectedReleaseUrl !== ""
						anchors { right: parent.right; rightMargin: 14; verticalCenter: parent.verticalCenter }
						text: qsTr("Open on GitHub")
						onClicked: Links.open(dialog.selectedReleaseUrl)
					}
				}

				Rectangle {
					id: detailHeaderDivider
					visible: dialog.selectedRelease !== null
					anchors { top: detailHeader.bottom; left: parent.left; right: parent.right }
					height: visible ? 1 : 0
					color: Theme.border
				}

				Flickable {
					id: rightFlickable
					objectName: "updateNotesFlickable"
					visible: dialog.selectedRelease !== null && dialog.hasMatchingDetail
					anchors {
						top: detailHeaderDivider.bottom
						left: parent.left
						right: parent.right
						bottom: parent.bottom
					}
					contentWidth: width
					contentHeight: selectedRichContent.height + 28
					boundsBehavior: Flickable.StopAtBounds
					clip: true

					ScrollBar.vertical: ThemedScrollBar { scrollActive: rightSmoothScroller.active }
					SmoothScroller {
						id: rightSmoothScroller
						parent: rightFlickable
						target: rightFlickable
					}

					RichContent {
						id: selectedRichContent
						objectName: "updateSelectedRichContent"
						x: 16
						y: 14
						segments: dialog.selectedReleaseSegments
						contentWidth: Math.max(120, rightFlickable.width - 32)
						fontSize: Theme.secondaryFontSize
					}
				}

				// Loading state while fetching single release notes.
				Item {
					id: detailLoadingBox
					objectName: "updateDetailLoading"
					visible: dialog.selectedRelease !== null && dialog.isDetailLoading
					anchors {
						top: detailHeaderDivider.bottom
						left: parent.left
						right: parent.right
						bottom: parent.bottom
					}
					Text {
						textFormat: Text.PlainText
						anchors.centerIn: parent
						width: Math.max(0, parent.width - 32)
						horizontalAlignment: Text.AlignHCenter
						text: qsTr("Loading release notes…")
						color: Theme.textMuted
						font.pixelSize: Theme.secondaryFontSize
						wrapMode: Text.Wrap
					}
				}
				// Error state with retry when fetching single release notes fails.
				Rectangle {
					id: detailErrorNotice
					objectName: "updateDetailErrorNotice"
					visible: dialog.selectedRelease !== null && !dialog.isDetailLoading && dialog.detailErrorText !== ""
					anchors {
						top: detailHeaderDivider.bottom
						left: parent.left
						right: parent.right
						margins: 16
					}
					height: visible ? detailErrorCol.implicitHeight + 20 : 0
					radius: Theme.radiusSmall
					color: Theme.errorSurface
					border.color: Theme.errorBorder
					Column {
						id: detailErrorCol
						anchors { left: parent.left; right: parent.right; top: parent.top; margins: 10 }
						spacing: 10
						Text {
							objectName: "updateDetailErrorText"
							textFormat: Text.PlainText
							width: parent.width
							text: dialog.detailErrorText
							color: Theme.dangerText
							font.pixelSize: Theme.smallFontSize
							wrapMode: Text.Wrap
						}
						DialogButton {
							objectName: "updateDetailRetryButton"
							small: true
							text: qsTr("Retry")
							enabled: Workspace.connectionState === "connected"
							onClicked: Workspace.loadReleaseNotes(dialog.selectedTag)
						}
					}
				}
				// Empty / loading placeholder when no release is selected or list is empty.
				Text {
					objectName: "updateReleasesEmptyText"
					textFormat: Text.PlainText
					visible: dialog.selectedRelease === null
					anchors.centerIn: parent
					width: Math.max(0, parent.width - 32)
					horizontalAlignment: Text.AlignHCenter
					text: {
						if (Workspace.releasesLoading)
							return qsTr("Loading releases…")
						if (Workspace.releases.length === 0)
							return qsTr("No releases found")
						return qsTr("Select a release to view its notes.")
					}
					color: Theme.textMuted
					font.pixelSize: Theme.secondaryFontSize
					wrapMode: Text.Wrap
				}
			}
		}

		// ---- Bottom Footer ----
		Item {
			id: bottomChrome
			anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
			height: Theme.dialogFooterHeight

			Rectangle {
				width: parent.width
				height: 1
				color: Theme.border
			}

			Row {
				anchors { right: parent.right; rightMargin: Theme.dialogPadding; verticalCenter: parent.verticalCenter }
				spacing: 10

				DialogButton {
					objectName: "updateCloseButton"
					text: qsTr("Close")
					onClicked: dialog.close()
				}
			}
		}
	}
}
