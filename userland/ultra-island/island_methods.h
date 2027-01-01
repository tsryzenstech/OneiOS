/* SPDX-License-Identifier: MIT */
#ifndef ONEIOS_ISLAND_METHODS_H
#define ONEIOS_ISLAND_METHODS_H

/* A hook is installed only on a method whose every type is the expected one. */
#import <objc/runtime.h>
#include <string.h>

/* GNU libobjc includes the argument frame size/offset after the type. */
static inline BOOL islandTypeMatches(const char *type, const char *expected)
{
    size_t len = strlen(expected);
    return !strncmp(type, expected, len) && type[len + strspn(type + len, "0123456789")] == '\0';
}

static inline Method checkedMethod(Class cls, SEL selector, const char *result, const char *argument)
{
    Method method = cls ? class_getInstanceMethod(cls, selector) : NULL;
    if (!method || method_getNumberOfArguments(method) != (argument ? 3 : 2))
        return NULL;
    char type[129] = {0};
    method_getReturnType(method, type, sizeof type - 1);
    if (!islandTypeMatches(type, result))
        return NULL;
    if (argument) {
        method_getArgumentType(method, 2, type, sizeof type - 1);
        if (!islandTypeMatches(type, argument))
            return NULL;
    }
    return method;
}

static inline BOOL methodTakes(Method method, const char *result, const char *const *arguments, unsigned count)
{
    if (!method || method_getNumberOfArguments(method) != count + 2)
        return NO;
    char type[129] = {0};
    method_getReturnType(method, type, sizeof type - 1);
    if (!islandTypeMatches(type, result))
        return NO;
    for (unsigned i = 0; i < count; ++i) {
        method_getArgumentType(method, i + 2, type, sizeof type - 1);
        if (!islandTypeMatches(type, arguments[i]))
            return NO;
    }
    return YES;
}

/* UIKit's public struct of four doubles, spelled out because a host test has no UIKit. */
#define ISLAND_CORNER_RADII "{UIRectCornerRadii=dddd}"

/* A method with exactly these types, or NULL. */
static inline Method exactMethod(Class cls, const char *name, const char *result, const char *const *arguments, unsigned count)
{
    Method method = cls ? class_getInstanceMethod(cls, sel_registerName(name)) : NULL;
    return methodTakes(method, result, arguments, count) ? method : NULL;
}

#endif
