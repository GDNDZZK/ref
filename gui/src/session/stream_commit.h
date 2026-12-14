#pragma once

#include <QStringView>
#include <QtTypes>

namespace refgui::session
{

qsizetype findSafeCommitOffset(QStringView markdown);
bool hasLinkReferenceDefinition(QStringView markdown);

} // namespace refgui::session
