################################################################################
#
# dream
#
################################################################################

# oneauto-radio (drm.rs) runs /usr/bin/dream -c 5 -f <fifo>.iq48 -w <fifo>.wav for the DRM mode. Dream's own build is
# qmake (and Qt for the GUI); the console build needs neither, so the sources of dream.pro's console configuration
# (sources.txt: no GUI, no sound-card back end, no hamlib, no pulse/portaudio) are compiled here by dream-build.sh. The
# same list and flags were built and run in a Debian container (CHANGELOG.md, "DRM").
DREAM_VERSION = 2.1.1
DREAM_SOURCE = dream-$(DREAM_VERSION)-svn808.tar.gz
DREAM_SITE = https://downloads.sourceforge.net/project/drm/dream/$(DREAM_VERSION)
DREAM_LICENSE = GPL-2.0+
DREAM_LICENSE_FILES = COPYING
DREAM_DEPENDENCIES = fftw-double faad2 zlib

# The status screen goes to stdout, not /dev/tty (the radio process reads it through a pipe); everything else is the
# console build's defaults.
define DREAM_STDOUT_SCREEN
	$(SED) 's|#define TTY_DEVICE "/dev/tty"|#define TTY_DEVICE "/dev/stdout"|' $(@D)/src/linux/ConsoleIO.cpp
endef
DREAM_POST_PATCH_HOOKS += DREAM_STDOUT_SCREEN

define DREAM_BUILD_CMDS
	$(TARGET_MAKE_ENV) CC="$(TARGET_CC)" CXX="$(TARGET_CXX)" CFLAGS="$(filter-out -D_FORTIFY_SOURCE=%,$(TARGET_CFLAGS))" \
		CXXFLAGS="$(filter-out -D_FORTIFY_SOURCE=%,$(TARGET_CXXFLAGS)) -std=gnu++11 -fpermissive -w" JOBS=$(PARALLEL_JOBS) \
		LDFLAGS="$(TARGET_LDFLAGS)" sh $(DREAM_PKGDIR)/dream-build.sh $(@D) $(DREAM_PKGDIR)/sources.txt
endef

define DREAM_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/dream $(TARGET_DIR)/usr/bin/dream
endef

$(eval $(generic-package))
