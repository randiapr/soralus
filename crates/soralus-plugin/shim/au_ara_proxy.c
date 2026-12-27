/**
 * Self-contained Audio Unit v2 + ARA 2.3 property proxy for Soralus (macOS).
 *
 * Wraps the AudioComponentPlugInInterface returned by published `truce-au` 7.0.2
 * without modifying `truce` itself, intercepting only the three Celemony ARA 2
 * Audio Unit v2 property IDs ('AraF', 'AraB', 'AraE') and forwarding every
 * other selector verbatim to `truce-au`.
 */

#include <AudioToolbox/AudioToolbox.h>
#include <stdint.h>
#include <stddef.h>

#define SORALUS_ARA_AU_MAGIC              0x41726121u /* 'Ara!' */
#define SORALUS_ARA_AU_PROP_FACTORY       0x41726146u /* 'AraF' */
#define SORALUS_ARA_AU_PROP_BINDING       0x41726142u /* 'AraB' */
#define SORALUS_ARA_AU_PROP_BINDING_ROLES 0x41726145u /* 'AraE' */
#define SORALUS_ARA_AU_LEGACY_BIND_SIZE   24u

typedef struct {
    uint32_t inOutMagicNumber;
    uint32_t _pad;
    const void *outFactory;
} SoralusAraAuFactory;

typedef struct {
    uint32_t inOutMagicNumber;
    uint32_t _pad;
    void *inDocumentControllerRef;
    const void *outPlugInExtension;
    uint32_t knownRoles;
    uint32_t assignedRoles;
} SoralusAraAuBinding;

/* Rust ARA callbacks implemented in soralus-plugin */
extern const void *soralus_ara_get_factory(void);
extern const void *soralus_ara_bind_document_controller(
    void *document_controller_ref,
    uint32_t known_roles,
    uint32_t assigned_roles);

/* Function pointer types matching AudioUnit v2 dispatch */
typedef OSStatus (*AuGetPropertyInfoFn)(
    void *self, AudioUnitPropertyID prop, AudioUnitScope scope,
    AudioUnitElement elem, UInt32 *outSize, Boolean *outWritable);
typedef OSStatus (*AuGetPropertyFn)(
    void *self, AudioUnitPropertyID prop, AudioUnitScope scope,
    AudioUnitElement elem, void *outData, UInt32 *ioSize);
typedef AudioComponentMethod (*AuLookupFn)(SInt16 selector);

static AuLookupFn g_inner_lookup = NULL;
static AuGetPropertyInfoFn g_inner_get_prop_info = NULL;
static AuGetPropertyFn g_inner_get_prop = NULL;

static OSStatus soralus_au_get_property_info(
    void *self, AudioUnitPropertyID prop, AudioUnitScope scope,
    AudioUnitElement elem, UInt32 *outSize, Boolean *outWritable)
{
    if (prop == SORALUS_ARA_AU_PROP_FACTORY) {
        if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
        if (elem != 0) return kAudioUnitErr_InvalidElement;
        if (outSize) *outSize = (UInt32)sizeof(SoralusAraAuFactory);
        if (outWritable) *outWritable = false;
        return noErr;
    }
    if (prop == SORALUS_ARA_AU_PROP_BINDING || prop == SORALUS_ARA_AU_PROP_BINDING_ROLES) {
        if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
        if (elem != 0) return kAudioUnitErr_InvalidElement;
        if (outSize) {
            *outSize = (prop == SORALUS_ARA_AU_PROP_BINDING_ROLES)
                ? (UInt32)sizeof(SoralusAraAuBinding)
                : SORALUS_ARA_AU_LEGACY_BIND_SIZE;
        }
        if (outWritable) *outWritable = false;
        return noErr;
    }
    return g_inner_get_prop_info
        ? g_inner_get_prop_info(self, prop, scope, elem, outSize, outWritable)
        : kAudioUnitErr_InvalidProperty;
}

static OSStatus soralus_au_get_property(
    void *self, AudioUnitPropertyID prop, AudioUnitScope scope,
    AudioUnitElement elem, void *outData, UInt32 *ioSize)
{
    if (prop == SORALUS_ARA_AU_PROP_FACTORY) {
        if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
        if (elem != 0) return kAudioUnitErr_InvalidElement;
        if (!outData || !ioSize || *ioSize < sizeof(SoralusAraAuFactory))
            return kAudioUnitErr_InvalidPropertyValue;
        SoralusAraAuFactory *f = (SoralusAraAuFactory *)outData;
        if (f->inOutMagicNumber != SORALUS_ARA_AU_MAGIC)
            return kAudioUnitErr_InvalidPropertyValue;
        f->outFactory = soralus_ara_get_factory();
        *ioSize = (UInt32)sizeof(SoralusAraAuFactory);
        return f->outFactory ? noErr : kAudioUnitErr_CannotDoInCurrentContext;
    }
    if (prop == SORALUS_ARA_AU_PROP_BINDING || prop == SORALUS_ARA_AU_PROP_BINDING_ROLES) {
        if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
        if (elem != 0) return kAudioUnitErr_InvalidElement;
        const UInt32 needed = (prop == SORALUS_ARA_AU_PROP_BINDING_ROLES)
            ? (UInt32)sizeof(SoralusAraAuBinding)
            : SORALUS_ARA_AU_LEGACY_BIND_SIZE;
        if (!outData || !ioSize || *ioSize < needed)
            return kAudioUnitErr_InvalidPropertyValue;
        SoralusAraAuBinding *b = (SoralusAraAuBinding *)outData;
        if (b->inOutMagicNumber != SORALUS_ARA_AU_MAGIC)
            return kAudioUnitErr_InvalidPropertyValue;
        const uint32_t known = (prop == SORALUS_ARA_AU_PROP_BINDING_ROLES) ? b->knownRoles : 0u;
        const uint32_t assigned = (prop == SORALUS_ARA_AU_PROP_BINDING_ROLES) ? b->assignedRoles : 0u;
        b->outPlugInExtension = soralus_ara_bind_document_controller(
            b->inDocumentControllerRef, known, assigned);
        *ioSize = needed;
        return b->outPlugInExtension ? noErr : kAudioUnitErr_CannotDoInCurrentContext;
    }
    return g_inner_get_prop
        ? g_inner_get_prop(self, prop, scope, elem, outData, ioSize)
        : kAudioUnitErr_InvalidProperty;
}

static AudioComponentMethod soralus_au_lookup(SInt16 selector) {
    if (selector == kAudioUnitGetPropertyInfoSelect) {
        return (AudioComponentMethod)soralus_au_get_property_info;
    }
    if (selector == kAudioUnitGetPropertySelect) {
        return (AudioComponentMethod)soralus_au_get_property;
    }
    return g_inner_lookup ? g_inner_lookup(selector) : NULL;
}

void *soralus_au_wrap_component_interface(void *raw_iface) {
    if (!raw_iface) return NULL;
    AudioComponentPlugInInterface *iface = (AudioComponentPlugInInterface *)raw_iface;
    if (iface->Lookup != soralus_au_lookup) {
        g_inner_lookup = iface->Lookup;
        if (g_inner_lookup) {
            g_inner_get_prop_info =
                (AuGetPropertyInfoFn)g_inner_lookup(kAudioUnitGetPropertyInfoSelect);
            g_inner_get_prop =
                (AuGetPropertyFn)g_inner_lookup(kAudioUnitGetPropertySelect);
        }
        iface->Lookup = soralus_au_lookup;
    }
    return raw_iface;
}
