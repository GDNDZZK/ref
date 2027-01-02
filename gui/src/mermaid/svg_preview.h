#pragma once

#include "mermaid/mermaid_renderer.h"

#include <QString>
#include <QStringView>

#include <optional>

namespace refgui::mermaid
{

inline constexpr qsizetype MaxSvgSourceBytes = 256 * 1024;
inline constexpr qsizetype MaxSvgOutputBytes = 512 * 1024;

// Validates and normalizes a static SVG document into a safe standalone UTF-8 subset
// suitable for QSvgRenderer (no external/local references, scripts, animations, or raw CSS).
MermaidRenderResult prepareSvgPreview(QStringView source);

// Completes a streaming SVG prefix by truncating to the last complete tag boundary and
// closing open container tags, returning std::nullopt when incomplete/unsafe/not yet visible.
std::optional<QString> completeSvgStreamingPrefix(QStringView source);

} // namespace refgui::mermaid
