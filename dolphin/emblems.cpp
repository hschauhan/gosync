// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

// The small pictures on the icons in Dolphin: a cloud on files that are only on
// Drive, a tick on those that are always here. gosyncd says which file gets
// which, for the folders that somebody has looked into. Dolphin never waits.

#include "gosyncd.h"

#include <KOverlayIconPlugin>

#include <QHash>
#include <QList>
#include <QLocalSocket>
#include <QTimer>
#include <QUrl>

#include <utility>

// Until the next try, if gosyncd is not there.
constexpr int Pause = 20 * 1000;

// The news about one of the two drives.
class Line : public QObject
{
    Q_OBJECT

public:
    explicit Line(const QString &at, QObject *parent)
        : QObject(parent)
        , m_at(at)
    {
        m_again.setSingleShot(true);
        m_again.setInterval(Pause);
        connect(&m_again, &QTimer::timeout, this, &Line::begin);
        connect(&m_to, &QLocalSocket::readyRead, this, &Line::hear);
        connect(&m_to, &QLocalSocket::stateChanged, this,
                [this](QLocalSocket::LocalSocketState s) {
                    if (s == QLocalSocket::UnconnectedState) {
                        // Without gosyncd, nobody knows.
                        clear();
                        m_again.start();
                    }
                });
        // Not in here: whoever loads this is not listening yet.
        QTimer::singleShot(0, this, &Line::begin);
    }

    ~Line() override
    {
        m_to.disconnect(this);
    }

    QStringList of(const QString &path) const
    {
        return icons(m_all.value(path));
    }

Q_SIGNALS:
    void changed(const QUrl &item, const QStringList &icons);

private:
    static QStringList icons(const QString &emblem)
    {
        if (emblem.isEmpty()) {
            return {};
        }
        return {QStringLiteral("emblem-gosync-") + emblem};
    }

    void begin()
    {
        if (m_to.state() == QLocalSocket::UnconnectedState) {
            m_greeted = false;
            m_to.connectToServer(m_at);
            // Refused at once: then the state may not have changed.
            if (m_to.state() == QLocalSocket::UnconnectedState) {
                m_again.start();
            }
        }
    }

    void clear()
    {
        const auto old = std::exchange(m_all, {});
        for (auto i = old.cbegin(); i != old.cend(); ++i) {
            Q_EMIT changed(QUrl::fromLocalFile(i.key()), {});
        }
    }

    void hear()
    {
        while (m_to.canReadLine()) {
            const QJsonObject o = Gosyncd::read(m_to.readLine());
            if (m_greeted) {
                news(o);
            } else if (Gosyncd::isGreeting(o)) {
                m_greeted = true;
                m_to.write(Gosyncd::question({QStringLiteral("emblems")}, {}));
            } else {
                return m_to.abort();
            }
        }
        if (m_to.bytesAvailable() > Gosyncd::Longest) {
            m_to.abort();
        }
    }

    void news(const QJsonObject &o)
    {
        if (o.contains(QLatin1String("off"))) {
            return clear();
        }
        const QString dir = o.value(QLatin1String("dir")).toString();
        if (!QDir::isAbsolutePath(dir)) {
            return;
        }
        const QJsonObject files = o.value(QLatin1String("files")).toObject();
        for (auto i = files.begin(); i != files.end(); ++i) {
            // Only what is right in this folder.
            const QString name = i.key(), emblem = i.value().toString();
            if (name.contains(QLatin1Char('/')) || name == QLatin1String(".")
                || name == QLatin1String("..")) {
                continue;
            }
            const QString path = dir + QLatin1Char('/') + name;
            if (m_all.value(path) == emblem) {
                continue;
            }
            if (emblem.isEmpty()) {
                m_all.remove(path);
            } else {
                m_all.insert(path, emblem);
            }
            Q_EMIT changed(QUrl::fromLocalFile(path), icons(emblem));
        }
    }

    QString m_at;
    QLocalSocket m_to;
    QTimer m_again;
    QHash<QString, QString> m_all;
    bool m_greeted = false;
};

class GoSyncEmblems : public KOverlayIconPlugin
{
    Q_OBJECT
    // An older Dolphin of KDE 5 leaves out plugins that do not say who they are.
    Q_PLUGIN_METADATA(IID "org.kde.overlayicon.gosync" FILE "emblems.json")

public:
    GoSyncEmblems()
    {
        const QStringList sockets = Gosyncd::sockets();
        for (const QString &at : sockets) {
            auto *l = new Line(at, this);
            connect(l, &Line::changed, this, &KOverlayIconPlugin::overlaysChanged);
            m_lines << l;
        }
    }

    QStringList getOverlays(const QUrl &item) override
    {
        if (!item.isLocalFile()) {
            return {};
        }
        const QString at =
            item.adjusted(QUrl::StripTrailingSlash).toLocalFile();
        for (const Line *l : std::as_const(m_lines)) {
            const QStringList icons = l->of(at);
            if (!icons.isEmpty()) {
                return icons;
            }
        }
        return {};
    }

private:
    QList<Line *> m_lines;
};

#include "emblems.moc"
