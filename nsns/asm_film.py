import re
src = open('/tmp/opencode/loosv/build_scene.py').read()
prefix = src[:src.index('# ----------------------------------------------------------------- vault')]
logo = src[src.index('# ----------------------------------------------------------------- logo'):src.index('# ----------------------------------------------------------------- cameras')]
logo = logo.replace('logo.location = (0, 0, 3.15)', 'logo.location = (0, 0, 2.55)')
logo = logo.replace('(0, 0, 3.15)', '(0, 0, 2.55)')
prefix = prefix.replace('F_END = 495', 'F_END = 1350')
prefix = prefix.replace('S2, S3, S4, S5 = 67, 163, 259, 373', 'S2,S3,S4,S5,S6,S7,S8,S9 = 169,281,450,619,788,956,1125,1238')
tail = open('/tmp/opencode/loosv/film_tail.py').read()
out = prefix + logo + tail
open('/tmp/opencode/loosv/build_film.py','w').write(out)
print('wrote build_film.py', len(out.splitlines()), 'lines')
