#!/bin/sh
set -eu
arch=$(uname -m)
for d in samurai pkgconf expat bzip2 xz cmake; do
 jpkg-local install /out/"$arch"/"$d"-[0-9]*-"$arch".jpkg --allow-unsigned
done
cmake --version |grep 4.5.2
cd /tmp
cat >CMakeLists.txt <<'CMAKE'
cmake_minimum_required(VERSION 3.25)
project(smoke LANGUAGES C CXX)
enable_testing()
find_package(EXPAT REQUIRED)
add_executable(check check.cpp check.c)
target_link_libraries(check PRIVATE EXPAT::EXPAT)
add_test(NAME run COMMAND check)
install(TARGETS check RUNTIME DESTINATION bin)
include(CPack)
CMAKE
cat >check.cpp <<'CPP'
#include <iostream>
extern "C" const char *c_test(void);
int main(){std::cout<<c_test()<<"\n";return 0;}
CPP
printf '%s\n' '#include <expat.h>' 'const char *c_test(void){return XML_ExpatVersion();}' >check.c
CC=clang CXX=clang++ cmake -G Ninja -S . -B build -DCMAKE_INSTALL_PREFIX=/tmp/test
cmake --build build -j 2
ctest --test-dir build --output-on-failure
cmake --install build
/tmp/test/bin/check|grep expat_
(cd build && cpack -G TGZ)
echo "PASS CMake 4.5.2, Ninja, C/C++, Expat discovery, CTest, install and CPack $arch"
