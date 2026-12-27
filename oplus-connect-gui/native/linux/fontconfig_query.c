#include <fontconfig/fontconfig.h>
#include <stddef.h>

typedef void (*oplus_fc_entry_cb)(
    size_t rank,
    const char *family,
    int has_han,
    void *user_data
);

static int query_with_config(
    FcConfig *config,
    const char *family_query,
    const char *lang,
    oplus_fc_entry_cb callback,
    void *user_data
) {
    if (!config || !family_query || !callback) {
        return -1;
    }

    FcPattern *pat = FcPatternCreate();
    if (!pat) {
        return -1;
    }

    if (!FcPatternAddString(pat, FC_FAMILY, (const FcChar8 *)family_query)) {
        FcPatternDestroy(pat);
        return -1;
    }

    if (lang && lang[0] != '\0') {
        if (!FcPatternAddString(pat, FC_LANG, (const FcChar8 *)lang)) {
            FcPatternDestroy(pat);
            return -1;
        }
    }

    FcConfigSubstitute(config, pat, FcMatchPattern);
    FcDefaultSubstitute(pat);

    FcResult result = FcResultMatch;
    FcFontSet *fs = FcFontSort(config, pat, FcTrue, NULL, &result);
    FcPatternDestroy(pat);
    if (!fs) {
        return -1;
    }

    size_t rank = 0;
    for (int i = 0; i < fs->nfont; i++) {
        FcPattern *font = fs->fonts[i];
        if (!font) {
            continue;
        }

        /* fontdb only loads outline fonts (TTF/OTF/TTC/OTC). */
        FcBool outline = FcTrue;
        if (FcPatternGetBool(font, FC_OUTLINE, 0, &outline) == FcResultMatch && !outline) {
            continue;
        }

        /* GPUI's CosmicTextSystem skips faces without ASCII 'm' when loading
         * primary and fallback families, so filter single-script non-Latin
         * fonts out before crossing FFI. */
        FcCharSet *charset = NULL;
        if (FcPatternGetCharSet(font, FC_CHARSET, 0, &charset) != FcResultMatch || !charset) {
            continue;
        }
        if (!FcCharSetHasChar(charset, (FcChar32)'m')) {
            continue;
        }

        int has_han = (FcCharSetHasChar(charset, 0x4E2D) /* 中 */
                       && FcCharSetHasChar(charset, 0x6587) /* 文 */)
            ? 1
            : 0;

        int emitted = 0;
        for (int j = 0;; j++) {
            FcChar8 *family = NULL;
            if (FcPatternGetString(font, FC_FAMILY, j, &family) != FcResultMatch) {
                break;
            }
            if (family && family[0] != '\0') {
                callback(rank, (const char *)family, has_han, user_data);
                emitted = 1;
            }
        }
        if (emitted) {
            rank++;
        }
    }

    FcFontSetDestroy(fs);
    return 0;
}

int oplus_fc_query_sans_serif(
    const char *lang,
    oplus_fc_entry_cb callback,
    void *user_data
) {
    if (!FcInit()) {
        return -1;
    }
    FcConfig *config = FcConfigReference(NULL);
    if (!config) {
        return -1;
    }
    int status = query_with_config(config, "sans-serif", lang, callback, user_data);
    FcConfigDestroy(config);
    return status;
}

int oplus_fc_query_sans_serif_with_config_file(
    const char *config_path,
    const char *lang,
    oplus_fc_entry_cb callback,
    void *user_data
) {
    if (!config_path || config_path[0] == '\0') {
        return -1;
    }
    FcConfig *config = FcConfigCreate();
    if (!config) {
        return -1;
    }
    if (!FcConfigParseAndLoad(config, (const FcChar8 *)config_path, FcTrue)) {
        FcConfigDestroy(config);
        return -1;
    }
    if (!FcConfigBuildFonts(config)) {
        FcConfigDestroy(config);
        return -1;
    }
    int status = query_with_config(config, "sans-serif", lang, callback, user_data);
    FcConfigDestroy(config);
    return status;
}
