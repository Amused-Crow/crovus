#!/bin/sh
# Verwijdert Crovus. Data (/Library/Application Support/Crovus) blijft staan, tenzij --purge.
set -u
launchctl bootout system/com.amusedcrow.crovus 2>/dev/null
rm -f /Library/LaunchDaemons/com.amusedcrow.crovus.plist
rm -rf /opt/crovus "/Applications/AmusedCrow/Crovus.app"
if [ "${1:-}" = "--purge" ]; then
    rm -rf "/Library/Application Support/Crovus" /Library/Logs/Crovus
    dscl . -delete /Users/_crovus 2>/dev/null
    dscl . -delete /Groups/_crovus 2>/dev/null
fi
pkgutil --forget com.amusedcrow.crovus >/dev/null 2>&1
