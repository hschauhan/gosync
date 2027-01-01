// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

// The way to gosyncd, for both plugins. See link.rs in gosync-service for the
// protocol: one line of JSON each time, and gosyncd greets first.
#pragma once

#include <QByteArray>
#include <QDir>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QString>
#include <QStringList>

namespace Gosyncd
{
// No line of gosyncd is longer.
constexpr qint64 Longest = 1024 * 1024;

// The sockets of this user's gosyncd: one for Google Drive, one for OneDrive.
inline QStringList sockets()
{
    QString data = qEnvironmentVariable("XDG_DATA_HOME");
    if (!QDir::isAbsolutePath(data)) {
        data = QDir::homePath() + QStringLiteral("/.local/share");
    }
    return {data + QStringLiteral("/gosync/control"),
            data + QStringLiteral("/gosync/onedrive/control")};
}

inline QJsonObject read(const QByteArray &line)
{
    return QJsonDocument::fromJson(line).object();
}

inline bool isGreeting(const QJsonObject &o)
{
    return o.value(QLatin1String("protocol")).toInt() == 1;
}

inline QByteArray question(const QStringList &words, const QStringList &paths)
{
    const QJsonObject with{
        {QStringLiteral("paths"), QJsonArray::fromStringList(paths)}};
    const QJsonObject o{
        {QStringLiteral("do"), QJsonArray::fromStringList(words)},
        {QStringLiteral("with"), with}};
    return QJsonDocument(o).toJson(QJsonDocument::Compact) + '\n';
}
}
