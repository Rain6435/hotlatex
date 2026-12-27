// Answers the Fontconfig calls of XeTeX from `/texmf/fonts.list`, which `pack.py` writes.
//
// Each line describes one font with tab-separated fields: file, index, weight, width, slant,
// families, styles, full names with the PostScript name. The last three hold several values separated by `|`.
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include "fontconfig/fontconfig.h"

struct FcPattern {
    std::string file;
    int index, weight, width, slant;
    std::vector<std::string> families, styles, full_names;
};

static std::vector<std::string> split(const std::string &text, char separator) {
    std::vector<std::string> parts;
    size_t start = 0;
    while (true) {
        size_t end = text.find(separator, start);
        parts.push_back(text.substr(start, end - start));
        if (end == std::string::npos)
            return parts;
        start = end + 1;
    }
}

extern "C" {

int FcGetVersion(void) { return FC_VERSION; }
FcBool FcInit(void) { return FcTrue; }
FcConfig *FcConfigGetCurrent(void) { return nullptr; }
FcPattern *FcNameParse(const FcChar8 *) { return nullptr; }
void FcPatternDestroy(FcPattern *) {}
FcObjectSet *FcObjectSetBuild(const char *, ...) { return nullptr; }
void FcObjectSetDestroy(FcObjectSet *) {}

FcFontSet *FcFontList(FcConfig *, FcPattern *, FcObjectSet *) {
    std::vector<FcPattern *> fonts;
    if (FILE *list = fopen("/texmf/fonts.list", "rb")) {
        std::string text;
        char chunk[4096];
        while (size_t count = fread(chunk, 1, sizeof chunk, list))
            text.append(chunk, count);
        fclose(list);
        for (const std::string &line : split(text, '\n')) {
            std::vector<std::string> field = split(line, '\t');
            if (field.size() != 8)
                continue;
            fonts.push_back(new FcPattern{field[0], atoi(field[1].c_str()), atoi(field[2].c_str()),
                                          atoi(field[3].c_str()), atoi(field[4].c_str()),
                                          split(field[5], '|'), split(field[6], '|'),
                                          split(field[7], '|')});
        }
    }
    FcFontSet *set = new FcFontSet;
    set->nfont = set->sfont = static_cast<int>(fonts.size());
    set->fonts = new FcPattern *[fonts.size() + 1];
    for (size_t i = 0; i < fonts.size(); i++)
        set->fonts[i] = fonts[i];
    return set;
}

FcResult FcPatternGetString(const FcPattern *font, const char *object, int n, FcChar8 **value) {
    const std::string *found = nullptr;
    if (strcmp(object, FC_FILE) == 0) {
        found = n == 0 ? &font->file : nullptr;
    } else {
        const std::vector<std::string> &names = strcmp(object, FC_FAMILY) == 0  ? font->families
                                                : strcmp(object, FC_STYLE) == 0 ? font->styles
                                                                                : font->full_names;
        if (n >= 0 && n < static_cast<int>(names.size()))
            found = &names[n];
    }
    if (found == nullptr)
        return FcResultNoMatch;
    *value = reinterpret_cast<FcChar8 *>(const_cast<char *>(found->c_str()));
    return FcResultMatch;
}

FcResult FcPatternGetInteger(const FcPattern *font, const char *object, int n, int *value) {
    if (n != 0)
        return FcResultNoMatch;
    *value = strcmp(object, FC_INDEX) == 0    ? font->index
             : strcmp(object, FC_WEIGHT) == 0 ? font->weight
             : strcmp(object, FC_WIDTH) == 0  ? font->width
                                              : font->slant;
    return FcResultMatch;
}

}
