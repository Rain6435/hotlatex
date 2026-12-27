/* The part of the Fontconfig API that XeTeX uses, answered from a list made at build time.
 * Scanning the fonts, as the real library does, would download all of them. */
#ifndef HLX_FONTCONFIG_H
#define HLX_FONTCONFIG_H

#ifdef __cplusplus
extern "C" {
#endif

typedef unsigned char FcChar8;
typedef int FcBool;
typedef struct FcPattern FcPattern;
typedef struct FcObjectSet FcObjectSet;
typedef struct FcConfig FcConfig;
typedef struct {
    int nfont;
    int sfont;
    FcPattern **fonts;
} FcFontSet;
typedef enum { FcResultMatch, FcResultNoMatch } FcResult;

/* Shown by `xetex --version`. */
#define FC_VERSION 0

#define FcFalse 0
#define FcTrue 1

#define FC_FAMILY "family"
#define FC_STYLE "style"
#define FC_FULLNAME "fullname"
#define FC_FILE "file"
#define FC_INDEX "index"
#define FC_WEIGHT "weight"
#define FC_WIDTH "width"
#define FC_SLANT "slant"
#define FC_FONTFORMAT "fontformat"

int FcGetVersion(void);
FcBool FcInit(void);
FcConfig *FcConfigGetCurrent(void);
FcPattern *FcNameParse(const FcChar8 *name);
void FcPatternDestroy(FcPattern *pattern);
FcObjectSet *FcObjectSetBuild(const char *first, ...);
void FcObjectSetDestroy(FcObjectSet *objects);
FcFontSet *FcFontList(FcConfig *config, FcPattern *pattern, FcObjectSet *objects);
FcResult FcPatternGetString(const FcPattern *pattern, const char *object, int n, FcChar8 **value);
FcResult FcPatternGetInteger(const FcPattern *pattern, const char *object, int n, int *value);

#ifdef __cplusplus
}
#endif
#endif
