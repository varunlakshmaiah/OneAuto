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

# Dream dlopen()s "libfaad2_drm.so", then "libfaad_drm.so", then "libfaad.so.2" (src/sourcedecoders/aac_codec.cpp), and
# only the DRM build decodes DRM audio. faad2 2.11.1 (Buildroot 2025.02, cmake) builds and installs libfaad_drm with
# its shared library; the name Dream asks for is the unversioned one, so the build stops if that is not in the target.
define DREAM_CHECK_FAAD_DRM
	[ -e $(TARGET_DIR)/usr/lib/libfaad_drm.so ] || { echo "dream: faad2 installed no libfaad_drm.so (DRM audio would not decode)" >&2; exit 1; }
endef
DREAM_POST_INSTALL_TARGET_HOOKS += DREAM_CHECK_FAAD_DRM

define DREAM_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/dream $(TARGET_DIR)/usr/bin/dream
endef

$(eval $(generic-package))
