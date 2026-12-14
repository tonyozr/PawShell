# The FreeBSD port of PawShell: what the ports tree (and poudriere) builds
# the package from. To use it from a ports tree, copy this folder to
# x11/pawshell (or into an overlay); README.md says how. pkg-descr and
# pkg-message are shared with `cargo xtask dist`, which makes a package
# straight from the sources.

PORTNAME=	pawshell
DISTVERSIONPREFIX=	v
DISTVERSION=	0.1.4
CATEGORIES=	x11

MAINTAINER=	tony.ozr@gmail.com
COMMENT=	Minimal desktop shell with a global menu bar and a dock
WWW=		https://github.com/tonyozr/PawShell

LICENSE=	MIT
LICENSE_FILE=	${WRKSRC}/LICENSE

ONLY_FOR_ARCHS=	aarch64 amd64
ONLY_FOR_ARCHS_REASON=	GPUI and its dependency crates support only these

# Linked: libxkbcommon and libxcb (USE_XORG). Loaded at run time: Vulkan
# (wgpu), EGL (its GL fallback, USE_GL); Wayland only under Wayland, which
# the session is not. Fonts come through fontdb, not fontconfig.
LIB_DEPENDS=	libxkbcommon.so:x11/libxkbcommon \
		libvulkan.so:graphics/vulkan-loader
# The session around the shell: the window manager, the settings it reads
# (GSettings, stored by dconf), D-Bus, opening files, keyboard layouts.
RUN_DEPENDS=	dbus-run-session:devel/dbus \
		gsettings:devel/glib20 \
		openbox:x11-wm/openbox \
		${LOCALBASE}/share/backgrounds/gnome/adwaita-l.jxl:x11-themes/gnome-backgrounds \
		${LOCALBASE}/share/fonts/cantarell-fonts/Cantarell-VF.otf:x11-fonts/cantarell-fonts \
		setxkbmap:x11/setxkbmap \
		xdg-open:devel/xdg-utils \
		${LOCALBASE}/lib/gio/modules/libdconfsettings.so:devel/dconf

USES=		cargo gl xorg
USE_GL=		egl
USE_GITHUB=	yes
GH_ACCOUNT=	tonyozr
GH_PROJECT=	PawShell
USE_XORG=	xcb

CARGO_BUILD_ARGS=	--package paw-shell
CARGO_INSTALL=	no

OPTIONS_DEFINE=		LOCK PICOM
OPTIONS_DEFAULT=	PICOM
LOCK_DESC=		Lock the screen after ten idle minutes (xautolock, i3lock)
PICOM_DESC=		Compositor: rounded corners, shadows, see-through dock and menus

LOCK_RUN_DEPENDS=	i3lock:deskutils/i3lock \
			xautolock:x11/xautolock
PICOM_RUN_DEPENDS=	picom:x11-wm/picom

do-install:
	${INSTALL_PROGRAM} ${CARGO_TARGET_DIR}/release/pawshell \
		${STAGEDIR}${PREFIX}/bin
	${INSTALL_SCRIPT} ${WRKSRC}/packaging/pawshell-session \
		${STAGEDIR}${PREFIX}/bin
	@${MKDIR} ${STAGEDIR}${DATADIR}/openbox
	${INSTALL_DATA} ${WRKSRC}/packaging/picom.conf ${STAGEDIR}${DATADIR}
	${INSTALL_DATA} ${WRKSRC}/packaging/openbox/rc.xml \
		${STAGEDIR}${DATADIR}/openbox
	cd ${WRKSRC}/packaging/openbox && \
		${COPYTREE_SHARE} themes ${STAGEDIR}${DATADIR}/openbox
	@${MKDIR} ${STAGEDIR}${PREFIX}/share/xsessions \
		${STAGEDIR}${PREFIX}/share/xdg-desktop-portal
	${INSTALL_DATA} ${WRKSRC}/packaging/xsessions/pawshell.desktop \
		${STAGEDIR}${PREFIX}/share/xsessions
	${INSTALL_DATA} \
		${WRKSRC}/packaging/xdg-desktop-portal/pawshell-portals.conf \
		${STAGEDIR}${PREFIX}/share/xdg-desktop-portal

.include <bsd.port.mk>
