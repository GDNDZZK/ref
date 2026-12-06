# The icon set (assets/icons) and the image provider that colours and rasterises it; the program
# icon (assets/app).
file(GLOB icon_files CONFIGURE_DEPENDS ${PROJECT_SOURCE_DIR}/../assets/icons/*.svg)

qt_add_library(refgui_icons STATIC
	app_icon.cpp
	app_icon.h
	icon_provider.cpp
	icon_provider.h
)

# The files keep their names under the prefix: ":/icons/check-16.svg".
qt_add_resources(refgui_icons icon_set
	PREFIX /icons
	BASE ${PROJECT_SOURCE_DIR}/../assets/icons
	FILES ${icon_files}
)

# ":/app/ref.svg", ":/app/ref-small.svg" and the sidebar's lockups ":/app/ref-lockup-small-dark.svg" and "-light".
qt_add_resources(refgui_icons app_icon
	PREFIX /app
	BASE ${PROJECT_SOURCE_DIR}/../assets/app
	FILES
		${PROJECT_SOURCE_DIR}/../assets/app/ref.svg
		${PROJECT_SOURCE_DIR}/../assets/app/ref-small.svg
		${PROJECT_SOURCE_DIR}/../assets/app/ref-lockup-small-dark.svg
		${PROJECT_SOURCE_DIR}/../assets/app/ref-lockup-small-light.svg
)

# Brand marks (assets/brand) mounted under the same ":/icons/" prefix.
qt_add_resources(refgui_icons brand_icons
	PREFIX /icons
	BASE ${PROJECT_SOURCE_DIR}/../assets/brand
	FILES ${PROJECT_SOURCE_DIR}/../assets/brand/github-16.svg
)

target_include_directories(refgui_icons PUBLIC ${PROJECT_SOURCE_DIR}/src)
target_link_libraries(refgui_icons PUBLIC Qt6::Quick PRIVATE Qt6::Svg)
refgui_configure_target(refgui_icons)
