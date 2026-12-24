#!/bin/sh
cd /home/.wine/drive_c/doom || exit 1
export SDL_RENDER_DRIVER=${SDL_RENDER_DRIVER:-software}   # or direct3d11, opengl: with a GPU
export SDL_FRAMEBUFFER_ACCELERATION=${SDL_FRAMEBUFFER_ACCELERATION:-0}
exec /usr/bin/wine64 chocolate-doom.exe -iwad freedoom1.wad ${DOOM_ARGS:--window -width 320 -height 200 -nosound -nomusic -warp 1 -skill 1}
