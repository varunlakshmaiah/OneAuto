################################################################################
#
# gst1-v4l2codecs
#
################################################################################

# R153: gst-plugins-bad's v4l2codecs plugin, built a second time from Buildroot's own gst-plugins-bad tarball (the
# same version and hash), with only -Dv4l2codecs=enabled and two patches of ours: the Pi 4 HEVC block's NC12 as DRM
# NV12 + SAND128 (1.26.0's, backported), and device discovery without gudev (OneAuto's image has mdev, so
# BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_V4L2CODECS, which needs udev, can't be set). Tier 3: nothing loads it before
# GStreamer starts, after the first frame. Its library links gst1-plugins-bad's libgstcodecs-1.0, which post-build.sh
# keeps because this plugin names it.
GST1_V4L2CODECS_VERSION = $(GST1_PLUGINS_BAD_VERSION)
GST1_V4L2CODECS_SOURCE = gst-plugins-bad-$(GST1_V4L2CODECS_VERSION).tar.xz
GST1_V4L2CODECS_SITE = $(GST1_PLUGINS_BAD_SITE)
# One download for both packages.
GST1_V4L2CODECS_DL_SUBDIR = gst1-plugins-bad
GST1_V4L2CODECS_LICENSE = LGPL-2.0+
GST1_V4L2CODECS_LICENSE_FILES = COPYING
GST1_V4L2CODECS_DEPENDENCIES = gst1-plugins-bad gst1-plugins-base gstreamer1
GST1_V4L2CODECS_CFLAGS = $(TARGET_CFLAGS) -std=c99 -D_GNU_SOURCE
GST1_V4L2CODECS_CONF_OPTS = \
	-Dauto_features=disabled \
	-Dv4l2codecs=enabled \
	-Dexamples=disabled \
	-Dtests=disabled \
	-Dtools=disabled \
	-Ddoc=disabled \
	-Dintrospection=disabled \
	-Dnls=disabled \
	-Dorc=disabled \
	-Dgpl=disabled \
	-Dglib-asserts=disabled \
	-Dglib-checks=disabled \
	-Dextra-checks=disabled

# Only the plugin: gst1-plugins-bad installs everything else.
define GST1_V4L2CODECS_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/buildroot-build/sys/v4l2codecs/libgstv4l2codecs.so \
		$(TARGET_DIR)/usr/lib/gstreamer-1.0/libgstv4l2codecs.so
endef

$(eval $(meson-package))
