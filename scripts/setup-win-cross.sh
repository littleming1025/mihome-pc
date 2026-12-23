#!/bin/sh
# 在 macOS 上一键搭建 Windows x86_64 交叉编译工具链：
#   zig 0.17.1（充当 mingw 前端 + lld 链接器）
#   niXman mingw-builds-binaries 16.2.0 ucrt-posix-seh（只取其导入库 lib/*.a）
#   ~/mingwshim/bin（把 rustc 的链接线翻译给 zig cc）
set -e
ZIG_VER=0.17.1
MINGW_VER=16.2.0
mkdir -p "$HOME/zig" "$HOME/mingw64" "$HOME/mingwshim/bin"

if [ ! -x "$HOME/zig/zig" ]; then
  echo ">> 下载 zig $ZIG_VER"
  curl -L -o /tmp/zig.tar.gz "https://ziglang.org/download/${ZIG_VER}/zig-macos-x86_64-${ZIG_VER}.tar.gz"
  rm -rf /tmp/zig-x && mkdir -p /tmp/zig-x
  tar -xzf /tmp/zig.tar.gz -C /tmp/zig-x --strip-components=1
  cp -R /tmp/zig-x/* "$HOME/zig/"
fi

if ! ls "$HOME/mingw64/x86_64-w64-mingw32/lib" >/dev/null 2>&1; then
  echo ">> 下载 niXman mingw-w64 $MINGW_VER ucrt-posix-seh"
  curl -L -o /tmp/mingw.7z "https://github.com/niXman/mingw-builds-binaries/releases/download/${MINGW_VER}-ucrt-posix-seh/x86_64-${MINGW_VER}-release-ucrt-posix-seh.7z"
  rm -rf /tmp/mingw-x && mkdir -p /tmp/mingw-x
  tar -xf /tmp/mingw.7z -C /tmp/mingw-x   # macOS 自带 bsdtar 可读 7z
  cp -R /tmp/mingw-x/* "$HOME/mingw64/"
fi

# libgcc_eh 别名（rustc 链接 _Unwind_* 用 -lgcc_eh）
cp -f "$HOME/mingw64/x86_64-w64-mingw32/lib/libgcc_s.a" \
      "$HOME/mingw64/x86_64-w64-mingw32/lib/libgcc_eh.a" 2>/dev/null || true

# gcc shim：剥掉 rustc 的 -l*/-nodefaultlibs/-Bstatic/-Bdynamic，显式补全系统导入库
cat > "$HOME/mingwshim/bin/x86_64-w64-mingw32-gcc" <<EOF
#!/bin/sh
M="$HOME/mingw64/x86_64-w64-mingw32/lib"
newargs=""
for a in "\$@"; do
  case "\$a" in
    -Wl,-Bdynamic|-Wl,-Bstatic|-nodefaultlibs) continue ;;
    -l*) continue ;;
  esac
  newargs="\$newargs \$a"
done
exec "$HOME/zig/zig" cc -target x86_64-windows-gnu \$newargs -L "\$M" \\
  -lkernel32 -luser32 -lgdi32 -lshell32 -ladvapi32 -lws2_32 -luserenv -lbcrypt \\
  -lole32 -loleaut32 -lsecur32 -lcrypt32 -lnormaliz -liphlpapi -lntdll -lmswsock \\
  -ldbghelp -lwinmm -lversion -lopengl32 -lgcc_eh \\
  -limm32 -luiautomationcore -ldwmapi -luxtheme -lcomctl32 -lcomdlg32 -lmsimg32 -lgdiplus
EOF
chmod +x "$HOME/mingwshim/bin/x86_64-w64-mingw32-gcc"

# 其余 binutils 直接转发 zig 子命令
for t in dlltool ar ranlib nm objdump strip windres; do
  cat > "$HOME/mingwshim/bin/x86_64-w64-mingw32-$t" <<EOF
#!/bin/sh
exec "$HOME/zig/zig" $t "\$@"
EOF
  chmod +x "$HOME/mingwshim/bin/x86_64-w64-mingw32-$t"
done

echo ">> 工具链就绪：$HOME/zig $HOME/mingw64 $HOME/mingwshim"