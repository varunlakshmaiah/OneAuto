################################################################################
#
# espeak-ng
#
################################################################################

# 1.52.0 (2024-12-12) is the newest release at 0.18.0. oneauto-speech's helper (oneauto-speechd) dlopen()s
# /usr/lib/libespeak-ng.so.1 and calls it in its synchronous mode; nothing links it and no espeak-ng program is run.
ESPEAK_NG_VERSION = 1.52.0
ESPEAK_NG_SITE = $(call github,espeak-ng,espeak-ng,$(ESPEAK_NG_VERSION))
ESPEAK_NG_LICENSE = GPL-3.0+, BSD-2-Clause, Apache-2.0, Unicode-DFS-2015
ESPEAK_NG_LICENSE_FILES = COPYING COPYING.BSD2 COPYING.APACHE COPYING.UCD
# The data is compiled by the espeak-ng program itself, which cannot run in a cross build: host-espeak-ng builds it
# natively, and only the languages OneAuto speaks are copied from it. The target builds the library alone.
ESPEAK_NG_DEPENDENCIES = host-espeak-ng
ESPEAK_NG_AUTORECONF = YES
HOST_ESPEAK_NG_AUTORECONF = YES
HOST_ESPEAK_NG_DEPENDENCIES =

# Without the engine's extras: no pcaudiolib (no audio output: the PCM comes back through the callback), no libsonic
# (no rate boost), no async mode (no thread: the helper's filter forbids them), no speech-player or klatt (no C++
# part), no mbrola. The host build is static: only its program and data are used.
ESPEAK_NG_COMMON_OPTS = --without-async --without-pcaudiolib --without-sonic --without-speechplayer --without-klatt \
	--without-mbrola --without-gradle
ESPEAK_NG_CONF_OPTS = $(ESPEAK_NG_COMMON_OPTS) --disable-static
HOST_ESPEAK_NG_CONF_OPTS = $(ESPEAK_NG_COMMON_OPTS) --disable-shared

# What the upstream's autogen.sh makes before autoreconf (automake's GNU files, the macro directory).
define ESPEAK_NG_PREPARE_AUTORECONF
	mkdir -p $(@D)/m4
	touch $(@D)/AUTHORS
	ln -sf ChangeLog.md $(@D)/NEWS
	ln -sf README.md $(@D)/README
endef
ESPEAK_NG_POST_PATCH_HOOKS += ESPEAK_NG_PREPARE_AUTORECONF
HOST_ESPEAK_NG_POST_PATCH_HOOKS += ESPEAK_NG_PREPARE_AUTORECONF

# The library only: the upstream's `all` also compiles every language's data with the program just built.
define ESPEAK_NG_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) src/libespeak-ng.la
endef

# The data of the languages in oneauto-speech's proto::LANGS (en and en-US are English, hi, kn, ta, te), from the host
# build: the phoneme tables, intonations, the dictionaries and the voice files. The voices' variants (voices/) and the
# other languages stay out. About 1.4 MB.
ESPEAK_NG_DATA_FILES = phondata phondata-manifest phonindex phontab intonations en_dict hi_dict kn_dict ta_dict te_dict
ESPEAK_NG_LANG_FILES = gmw/en gmw/en-US inc/hi dra/kn dra/ta dra/te

define ESPEAK_NG_INSTALL_TARGET_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) DESTDIR=$(TARGET_DIR) install-libLTLIBRARIES
	$(foreach f,$(ESPEAK_NG_DATA_FILES),\
		$(INSTALL) -D -m 0644 $(HOST_DIR)/share/espeak-ng-data/$(f) $(TARGET_DIR)/usr/share/espeak-ng-data/$(f)$(sep))
	$(foreach f,$(ESPEAK_NG_LANG_FILES),\
		$(INSTALL) -D -m 0644 $(HOST_DIR)/share/espeak-ng-data/lang/$(f) $(TARGET_DIR)/usr/share/espeak-ng-data/lang/$(f)$(sep))
endef

$(eval $(autotools-package))
$(eval $(host-autotools-package))
