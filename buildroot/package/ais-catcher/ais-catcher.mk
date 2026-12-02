################################################################################
#
# ais-catcher
#
################################################################################

# Newest tag at 0.15.0 (v0.71). oneauto-radio (arbiter.rs AIS) runs /usr/bin/AIS-catcher with -o 1 (NMEA on stdout).
AIS_CATCHER_VERSION = v0.71
AIS_CATCHER_SITE = $(call github,jvde-github,AIS-catcher,$(AIS_CATCHER_VERSION))
AIS_CATCHER_LICENSE = GPL-3.0+
AIS_CATCHER_LICENSE_FILES = LICENSE
AIS_CATCHER_DEPENDENCIES = host-pkgconf librtlsdr libusb
# RTL-SDR only; API and WEBVIEWER (and DELIVERY, which needs API) take out the tracker, the HTTP servers, the web
# pages and the webhooks/MQTT. The other libraries are optional ones that are found when present.
AIS_CATCHER_CONF_OPTS = -DRTLSDR=ON -DAPI=OFF -DWEBVIEWER=OFF -DDELIVERY=OFF -DAIRSPY=OFF -DAIRSPYHF=OFF \
	-DHACKRF=OFF -DHYDRASDR=OFF -DSDRPLAY=OFF -DSOAPYSDR=OFF -DSOXR=OFF -DZLIB=OFF -DSAMPLERATE=OFF -DZMQ=OFF \
	-DPSQL=OFF -DSQLITE=OFF -DOPENSSL=OFF -DNMEA2000=OFF

$(eval $(cmake-package))
