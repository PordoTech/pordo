use super::*;
use crate::jobs::Job;
use crate::{
    bilibili::{
        self, Account, Bilibili, Detail, LoginPoll, Playback, QrCode, SearchKind, SearchPage,
        Uploader,
    },
    credentials::{SystemVault, Vault},
};
mod cards;
mod controls;
mod updates;
mod updates_ui;

#[derive(Clone)]
struct Active {
    media_path: PathBuf,
    detail: Detail,
    part: usize,
    playback: Playback,
}
struct Prepared {
    source: bilibili::Source,
    path: String,
    active: Active,
    resume: Option<f64>,
    keep_position: bool,
}

struct Playing {
    path: String,
    source: bilibili::Source,
}

#[derive(Default)]
pub(super) struct State {
    pub(in crate::app) updates: updates::State,
    api: Option<Arc<Bilibili>>,
    account: Option<Account>,
    init: Option<Job<(Arc<Bilibili>, Option<Account>)>>,
    save: Option<Job<()>>,
    qr_job: Option<Job<QrCode>>,
    qr: Option<(QrCode, qrcodegen::QrCode, Instant)>,
    poll: Option<Job<LoginPoll>>,
    poll_at: Option<Instant>,
    keyword: String,
    searched: String,
    kind: SearchKind,
    searched_kind: SearchKind,
    uploaders: Vec<Uploader>,
    creator: Option<Uploader>,
    pending_creator: Option<Uploader>,
    uploads: Vec<bilibili::Video>,
    uploads_job: Option<Job<SearchPage>>,
    uploads_page: usize,
    uploads_more: bool,
    search: Option<Job<SearchPage>>,
    videos: Vec<bilibili::Video>,
    page: usize,
    has_more: bool,
    detail_job: Option<Job<Detail>>,
    detail: Option<Detail>,
    part: usize,
    resolve: Option<Job<Playback>>,
    ready: Option<Playback>,
    prepare: Option<Job<Prepared>>,
    playing: Option<Playing>,
    active: Option<Active>,
    status: String,
    auth_status: String,
    auto_play: bool,
    requested_page: usize,
    resume: Option<f64>,
    keep_position: bool,
    pub(super) resume_speed: Option<f32>,
    pub(in crate::app) previews: cards::Previews,
}
impl State {
    pub(super) fn stop(&mut self) {
        self.cancel_discovery();
        self.playing = None;
        self.active = None;
        self.resume_speed = None;
    }
    pub(super) fn record_path(&self, source: Option<&PathBuf>) -> Option<String> {
        self.active
            .as_ref()
            .filter(|active| source == Some(&active.media_path))?;
        self.playing.as_ref().map(|p| p.path.clone())
    }
    pub(super) fn cancel_discovery(&mut self) {
        self.pending_creator = None;
        self.previews.cancel_pending();
        self.search = None;
        self.uploads_job = None;
        self.detail_job = None;
        self.resolve = None;
        self.prepare = None;
        self.auto_play = false;
        self.keep_position = false;
    }
    fn begin_video(&mut self, job: Job<Detail>, page: usize, resume: Option<f64>) {
        self.cancel_discovery();
        self.detail = None;
        self.ready = None;
        self.status.clear();
        self.requested_page = page;
        self.resume = resume;
        self.auto_play = true;
        self.detail_job = Some(job);
    }
    fn close_login(&mut self) {
        self.qr = None;
        self.qr_job = None;
        self.poll = None;
        self.poll_at = None;
    }
    fn busy(&self) -> bool {
        self.init.is_some()
            || self.search.is_some()
            || self.uploads_job.is_some()
            || self.detail_job.is_some()
            || self.resolve.is_some()
            || self.prepare.is_some()
    }
}
impl App {
    pub(in crate::app) fn bilibili_skip_source(&self) -> Option<(String, u64, f64)> {
        if !self.bilibili_controls_available() {
            return None;
        }
        let active = self.online_video.active.as_ref()?;
        Some((
            active.detail.bvid.clone(),
            active.playback.cid,
            active.playback.duration,
        ))
    }

    pub(super) fn bilibili_skip_audio_source(&self) -> Option<bilibili::AnalysisSource> {
        let state = &self.online_video;
        let active = state.active.as_ref()?;
        if active.part != state.part && (state.resolve.is_some() || state.prepare.is_some()) {
            return None;
        }
        let source = &state.playing.as_ref()?.source;
        source.analysis_audio.clone().or_else(|| {
            source.audio.is_none().then(|| bilibili::AnalysisSource {
                url: source.video.clone(),
                bitrate: None,
            })
        })
    }
    pub(super) fn cancel_video_discovery(&mut self) {
        if self.workspace.page == workspace::Page::Playing
            && self.player.is_none()
            && self.online_video.busy()
        {
            self.loading = false;
        }
        self.online_video.cancel_discovery();
    }
    fn begin_bilibili_playback(
        &mut self,
        job: Job<Detail>,
        page: usize,
        resume: Option<f64>,
        title: String,
    ) {
        // Navigate before storing the job: navigation cancels discovery requests.
        self.navigate(workspace::Page::Playing);
        self.online_music.cancel_playback();
        self.online_origin = None;
        self.torrent_job = None;
        self.workspace.resume = None;
        self.player = None;
        self.source = None;
        self.media_info = None;
        self.artwork = None;
        self.video.clear();
        self.subtitle_job = None;
        self.subtitles.clear();
        self.subtitle_status.clear();
        self.subtitle_skipped.clear();
        self.subtitle_metrics.clear();
        self.lyric_generation = Default::default();
        self.pending_seek = None;
        self.scrub = 0.0;
        self.scrubbing = false;
        self.error = None;
        self.playback_warning = None;
        self.online_video.stop();
        self.video_skip = Default::default();
        self.set_active_queue(false);
        self.mode = UiMode::Video;
        self.ui_kind_music = Some(false);
        self.loading = true;
        self.title = title;
        self.online_video.begin_video(job, page, resume);
    }
    pub(in crate::app) fn bilibili_danmaku_source(&self) -> Option<(Arc<Bilibili>, u64)> {
        if !self.bilibili_controls_available() {
            return None;
        }
        let active = self.online_video.active.as_ref()?;
        Some((
            self.online_video.api.clone()?,
            active.detail.parts.get(active.part)?.cid,
        ))
    }
    pub(in crate::app) fn bilibili_cover_url(&self) -> Option<String> {
        self.bilibili_controls_available()
            .then(|| self.online_video.active.as_ref()?.detail.cover.clone())
            .flatten()
    }
    fn favorite_creator_ids(&self) -> std::collections::HashSet<u64> {
        self.library
            .creators
            .iter()
            .filter(|r| r.favorite)
            .map(|r| r.uploader.mid)
            .collect()
    }
    fn toggle_creator_favorite(&mut self, creator: &Uploader) {
        if let Err(error) = self.library.toggle_creator(creator) {
            self.error = Some(error.to_string());
        } else {
            self.queue_video_updates(false, None);
        }
    }
    fn open_bilibili_creator(&mut self, creator: Uploader) {
        self.show_online_video();
        self.online_video.cancel_discovery();
        self.online_video.auto_play = false;
        self.online_video.detail = None;
        self.online_video.ready = None;
        self.online_video.uploads.clear();
        self.online_video.creator = Some(creator.clone());
        self.online_video.status.clear();
        if self.online_video.api.is_some() {
            self.creator_uploads(creator, 1);
        } else {
            self.online_video.pending_creator = Some(creator);
        }
    }
    pub(super) fn video_creator_favorites(&mut self, ui: &mut Ui, query: &str) -> bool {
        let creators = self.library.favorite_creators(query);
        if creators.is_empty() {
            return false;
        }
        let l = self.settings.language;
        ui.label(
            RichText::new(l.text("收藏UP主", "Favorite creators"))
                .size(20.0)
                .strong(),
        );
        ui.add_space(10.0);
        let favorites = self.favorite_creator_ids();
        match cards::creators(
            ui,
            &mut self.online_video.previews,
            &creators,
            l,
            &favorites,
        ) {
            Some(cards::Action::Creator(creator)) => self.open_bilibili_creator(creator),
            Some(cards::Action::FavoriteCreator(creator)) => self.toggle_creator_favorite(&creator),
            _ => {}
        }
        ui.add_space(16.0);
        true
    }
    pub(super) fn show_online_video(&mut self) {
        if self.workspace.page != workspace::Page::Video {
            self.navigate(workspace::Page::Video);
        }
        self.workspace.video_tab = 1;
        self.ensure_video_api();
    }
    fn ensure_video_api(&mut self) {
        let state = &mut self.online_video;
        if state.api.is_none() && state.init.is_none() {
            state.init = Some(Job::spawn(|_| async move {
                let saved =
                    tokio::task::spawn_blocking(|| SystemVault.get(&Settings::bilibili_target()))
                        .await??;
                let saved = saved.filter(|s| !s.is_empty()).map(|s| serde_json::from_str::<bilibili::Session>(&s)).transpose()
                    .map_err(|_| anyhow::anyhow!("已保存的B站会话无效，请退出后重试 / Invalid saved Bilibili session; sign out and retry"))?;
                let api = Arc::new(Bilibili::new(saved.as_ref())?);
                let account = if saved.is_some() {
                    api.account().await.ok()
                } else {
                    None
                };
                let api = if saved.is_some() && account.is_none() {
                    Arc::new(Bilibili::new(None)?)
                } else {
                    api
                };
                Ok((api, account))
            }));
        }
    }
    pub(super) fn open_bilibili_record(
        &mut self,
        bvid: String,
        record: &library::Record,
        resume: bool,
    ) {
        self.show_online_video();
        self.online_video.requested_page = reqwest::Url::parse(&record.path)
            .ok()
            .and_then(|u| {
                u.query_pairs()
                    .find(|(k, _)| k == "p")
                    .and_then(|(_, v)| v.parse().ok())
            })
            .unwrap_or(1);
        self.online_video.resume = resume.then(|| record.resume_at()).flatten();
        self.online_video.auto_play = true;
        // The initializer is asynchronous; retain a stable BV ID until it finishes.
        self.online_video.keyword = bvid;
        if self.online_video.api.is_some() {
            self.video_search(1);
        }
    }
    fn video_search(&mut self, page: usize) {
        let Some(api) = self.online_video.api.clone() else {
            return;
        };
        let state = &mut self.online_video;
        let keyword = if page == 1 {
            state.keyword.trim().to_owned()
        } else {
            state.searched.clone()
        };
        if keyword.is_empty() {
            return;
        }
        state.status.clear();
        state.search = None;
        state.detail = None;
        state.detail_job = None;
        state.resolve = None;
        state.ready = None;
        state.prepare = None;
        let kind = if page == 1 {
            state.kind
        } else {
            state.searched_kind
        };
        state.creator = None;
        state.uploads_job = None;
        if let Some(id) =
            bilibili::video_id(&keyword).filter(|_| kind != SearchKind::Uploader || state.auto_play)
        {
            if let Ok(url) = reqwest::Url::parse(&keyword)
                && let Some(page) = url
                    .query_pairs()
                    .find(|(k, _)| k == "p")
                    .and_then(|(_, v)| v.parse().ok())
            {
                state.requested_page = page;
            }
            let job = Job::spawn(move |_| async move { api.detail(&id).await });
            let (page, resume) = (state.requested_page, state.resume);
            self.begin_bilibili_playback(job, page, resume, keyword);
            return;
        }
        state.search = None;
        if page == 1 {
            state.previews.cancel_pending();
            state.videos.clear();
            state.uploaders.clear();
            state.searched_kind = kind;
            state.searched = keyword.clone();
        }
        state.page = page;
        state.search = Some(Job::spawn(move |_| async move {
            api.search(&keyword, page, kind).await
        }));
    }
    fn creator_uploads(&mut self, creator: Uploader, page: usize) {
        let Some(api) = self.online_video.api.clone() else {
            return;
        };
        let state = &mut self.online_video;
        state.search = None;
        state.detail_job = None;
        state.resolve = None;
        state.prepare = None;
        state.ready = None;
        state.detail = None;
        state.status.clear();
        if page == 1 {
            state.uploads.clear();
            state.creator = Some(creator.clone());
        }
        state.uploads_page = page;
        state.uploads_job = Some(Job::spawn(move |_| async move {
            api.uploads(creator.mid, page).await
        }));
    }
    fn video_resolve(&mut self, quality: u32) {
        let state = &mut self.online_video;
        let Some((api, detail)) = state.api.clone().zip(state.detail.as_ref()) else {
            return;
        };
        let Some(part) = detail.parts.get(state.part) else {
            return;
        };
        let (bvid, cid) = (detail.bvid.clone(), part.cid);
        state.status.clear();
        state.ready = None;
        state.prepare = None;
        state.resolve = Some(Job::spawn(move |_| async move {
            api.resolve(&bvid, cid, quality).await
        }));
    }
    fn play_bilibili(&mut self) {
        let state = &mut self.online_video;
        let Some((api, playback)) = state.api.clone().zip(state.ready.clone()) else {
            return;
        };
        let Some(detail) = &state.detail else { return };
        let path = format!(
            "https://www.bilibili.com/video/{}?p={}",
            detail.bvid, detail.parts[state.part].page
        );
        state.status.clear();
        let detail = detail.clone();
        let part = state.part;
        let resume = state.resume;
        let keep_position = state.keep_position;
        state.prepare = Some(Job::spawn(move |_| async move {
            let source = bilibili::start(api, playback.clone()).await?;
            let active = Active {
                media_path: PathBuf::from(&source.video),
                detail,
                part,
                playback,
            };
            Ok(Prepared {
                source,
                path,
                active,
                resume,
                keep_position,
            })
        }));
    }
    pub(super) fn cloud_video_account_busy(&self) -> bool {
        self.online_video.save.is_some()
            || self.online_video.poll.is_some()
            || self.online_video.qr.is_some()
    }
    pub(super) fn cloud_video_session(&self) -> anyhow::Result<Option<String>> {
        if self.cloud_video_account_busy() {
            return Ok(None);
        }
        SystemVault.get(&Settings::bilibili_target())
    }
    pub(super) fn apply_cloud_video_session(&mut self, value: &str) -> anyhow::Result<()> {
        if !value.is_empty() {
            let session: bilibili::Session = serde_json::from_str(value)
                .map_err(|_| anyhow::anyhow!("Invalid synced Bilibili session"))?;
            Bilibili::new(Some(&session))?;
        }
        SystemVault.set(&Settings::bilibili_target(), Some(value))?;
        if value.is_empty() {
            self.reset_video_account();
        } else {
            let active = self.online_video.api.is_some() || self.online_video.init.is_some();
            let state = &mut self.online_video;
            state.close_login();
            state.init = None;
            state.api = None;
            state.account = None;
            state.ready = None;
            state.resolve = None;
            state.auth_status.clear();
            if active {
                self.ensure_video_api();
            }
        }
        Ok(())
    }
    fn video_sign_out(&mut self) {
        self.reset_video_account();
        self.online_video.save = Some(Job::spawn(|_| async {
            tokio::task::spawn_blocking(|| SystemVault.set(&Settings::bilibili_target(), Some("")))
                .await??;
            Ok(())
        }));
    }
    fn reset_video_account(&mut self) {
        // Drop playback before its loopback transport, including in-flight reads.
        if self.online_video.playing.is_some() {
            self.update_library();
            self.player = None;
            self.source = None;
            self.video.clear();
            self.media_info = None;
            self.loading = false;
        }
        let state = &mut self.online_video;
        state.stop();
        state.close_login();
        state.init = None;
        state.account = None;
        state.ready = None;
        state.detail = None;
        state.api = Bilibili::new(None).ok().map(Arc::new);
        state.auth_status = self
            .settings
            .language
            .text("已退出登录", "Signed out")
            .into();
    }
    pub(super) fn poll_online_video(&mut self, ctx: &egui::Context) {
        self.online_video.previews.poll(ctx);
        let auth_visible = self.settings_open && self.preferences_tab == PrefTab::Video;
        let mut resolve = false;
        let mut play = false;
        let mut pending_record = false;
        let mut pending_creator = None;
        let state = &mut self.online_video;
        if !auth_visible {
            state.close_login();
        }
        if let Some(result) = state.init.as_ref().and_then(Job::poll) {
            state.init = None;
            match result {
                Ok((api, account)) => {
                    state.api = Some(api);
                    state.account = account;
                    pending_record = state.auto_play;
                    pending_creator = state.pending_creator.take();
                }
                Err(e) => state.auth_status = e.to_string(),
            }
        }
        if let Some(result) = state.save.as_ref().and_then(Job::poll) {
            state.save = None;
            if let Err(e) = result {
                state.auth_status = format!("无法保存账号状态 / Cannot save account state: {e}");
            }
        }
        if let Some(result) = state.qr_job.as_ref().and_then(Job::poll) {
            state.qr_job = None;
            match result {
                Ok(qr) => {
                    match qrcodegen::QrCode::encode_text(&qr.url, qrcodegen::QrCodeEcc::Medium) {
                        Ok(image) => {
                            state.qr = Some((qr, image, Instant::now()));
                            state.poll_at = Some(Instant::now());
                        }
                        Err(_) => {
                            state.auth_status = "无法生成二维码 / Cannot generate QR code".into()
                        }
                    }
                }
                Err(e) => state.auth_status = e.to_string(),
            }
        }
        if state
            .qr
            .as_ref()
            .is_some_and(|(_, _, start)| start.elapsed() >= Duration::from_secs(180))
        {
            state.qr = None;
            state.poll = None;
            state.poll_at = None;
            state.auth_status =
                "二维码已过期，请重新获取 / QR code expired; request a new one".into();
        }
        if let Some(result) = state.poll.as_ref().and_then(Job::poll) {
            state.poll = None;
            state.poll_at = Some(Instant::now() + Duration::from_secs(2));
            match result {
                Ok(LoginPoll::SignedIn(session, account)) => {
                    self.danmaku = Default::default();
                    state.account = Some(account);
                    state.qr = None;
                    state.poll_at = None;
                    state.auth_status = "登录成功 / Signed in".into();
                    state.ready = None;
                    state.resolve = None;
                    resolve = state.detail.is_some();
                    state.save = Some(Job::spawn(move |_| async move {
                        let value = serde_json::to_string(&session)?;
                        tokio::task::spawn_blocking(move || {
                            SystemVault.set(&Settings::bilibili_target(), Some(&value))
                        })
                        .await??;
                        Ok(())
                    }));
                }
                Ok(LoginPoll::Expired) => {
                    state.qr = None;
                    state.poll_at = None;
                    state.auth_status = "二维码已过期 / QR code expired".into();
                }
                Ok(LoginPoll::Waiting) => state.auth_status.clear(),
                Ok(LoginPoll::Confirm) => {
                    state.auth_status = self
                        .settings
                        .language
                        .text("请在手机上确认登录", "Confirm sign-in on your phone")
                        .into()
                }
                Err(e) => state.auth_status = e.to_string(),
            }
        }
        if auth_visible
            && state.poll.is_none()
            && state.poll_at.is_some_and(|at| Instant::now() >= at)
            && let Some(((qr, _, _), api)) = state.qr.as_ref().zip(state.api.clone())
        {
            let key = qr.qrcode_key.clone();
            state.poll = Some(Job::spawn(
                move |_| async move { api.poll_login(&key).await },
            ));
        }
        if let Some(result) = state.search.as_ref().and_then(Job::poll) {
            state.search = None;
            match result {
                Ok(page) => {
                    state.has_more = page.has_more;
                    state.videos.extend(page.videos);
                    state.uploaders.extend(page.uploaders);
                    if state.videos.is_empty() && state.uploaders.is_empty() {
                        state.status = "没有搜索结果 / No results".into();
                    }
                }
                Err(e) => {
                    state.status = e.to_string();
                    state.has_more = false;
                }
            }
        }
        if let Some(result) = state.uploads_job.as_ref().and_then(Job::poll) {
            state.uploads_job = None;
            match result {
                Ok(page) => {
                    state.uploads_more = page.has_more;
                    state.uploads.extend(page.videos);
                    if state.uploads.is_empty() {
                        state.status = "暂无投稿视频 / No uploaded videos".into();
                    }
                }
                Err(error) => {
                    state.status = error.to_string();
                    state.uploads_more = false;
                }
            }
        }
        if let Some(result) = state.detail_job.as_ref().and_then(Job::poll) {
            state.detail_job = None;
            match result {
                Ok(detail) => {
                    state.part = detail
                        .parts
                        .iter()
                        .position(|p| p.page as usize == state.requested_page)
                        .unwrap_or(0);
                    state.detail = Some(detail);
                    resolve = true;
                }
                Err(e) => {
                    state.status = e.to_string();
                    state.auto_play = false;
                    if self.workspace.page == workspace::Page::Playing {
                        self.loading = false;
                        self.error = Some(e.to_string());
                    }
                }
            }
        }
        if let Some(result) = state.resolve.as_ref().and_then(Job::poll) {
            state.resolve = None;
            match result {
                Ok(playback) => {
                    state.ready = Some(playback);
                    play = state.auto_play;
                    state.auto_play = false;
                }
                Err(e) => {
                    state.status = e.to_string();
                    state.auto_play = false;
                    if self.workspace.page == workspace::Page::Playing {
                        self.loading = false;
                        self.error = Some(e.to_string());
                    }
                }
            }
        }
        let prepared = state.prepare.as_ref().and_then(Job::poll);
        if prepared.is_some() {
            state.prepare = None;
        }
        if let Some(result) = prepared {
            match result {
                Ok(prepared) => {
                    let Prepared {
                        source,
                        path,
                        active,
                        resume,
                        keep_position,
                    } = prepared;
                    let title = if active.detail.parts.len() > 1 {
                        format!(
                            "{} · {}",
                            active.detail.title, active.detail.parts[active.part].part
                        )
                    } else {
                        active.detail.title.clone()
                    };
                    let (resume, playing) = if keep_position {
                        self.player
                            .as_ref()
                            .map(|p| {
                                (
                                    Some(
                                        self.pending_seek
                                            .map_or_else(|| p.position(), |(_, pos)| pos),
                                    ),
                                    p.is_playing(),
                                )
                            })
                            .unwrap_or((resume, true))
                    } else {
                        (resume, true)
                    };
                    let speed = if keep_position {
                        self.player.as_ref().map(Player::speed)
                    } else {
                        None
                    };
                    let subtitles = keep_position.then(|| {
                        (
                            std::mem::take(&mut self.subtitles),
                            std::mem::take(&mut self.subtitle_skipped),
                            std::mem::take(&mut self.subtitle_metrics),
                        )
                    });
                    self.set_active_queue(false);
                    self.queue = Default::default();
                    self.workspace.resume = None;
                    self.torrent_job = None;
                    self.load_media_inputs(
                        source.video.clone(),
                        false,
                        None,
                        Some((source.audio.clone(), source.duration)),
                    );
                    self.title = title;
                    self.online_video.playing = Some(Playing {
                        path: path.clone(),
                        source,
                    });
                    self.online_video.active = Some(active);
                    self.online_video.resume_speed = speed;
                    self.online_video.resume = None;
                    self.workspace.resume = resume.map(|position| (path, position));
                    self.online_video.cancel_discovery();
                    if let Some(player) = &self.player {
                        player.set_playing(playing);
                    }
                    if let Some((subtitles, skipped, metrics)) = subtitles {
                        self.subtitles = subtitles;
                        self.subtitle_skipped = skipped;
                        self.subtitle_metrics = metrics;
                    }
                }
                Err(e) => {
                    self.online_video.status = e.to_string();
                    if self.workspace.page == workspace::Page::Playing {
                        self.loading = false;
                        self.error = Some(e.to_string());
                    }
                }
            }
        }
        if resolve {
            self.video_resolve(bilibili::DEFAULT_QUALITY);
        }
        if play {
            self.play_bilibili();
        }
        if pending_record {
            self.video_search(1);
        }
        if let Some(creator) = pending_creator {
            self.creator_uploads(creator, 1);
        }
        if auth_visible
            || (self.workspace.page == workspace::Page::Video && self.workspace.video_tab == 1)
            || self.online_video.prepare.is_some()
            || self.online_video.resolve.is_some()
            || self.online_video.save.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
    pub(super) fn preferences_video_sources(&mut self, ui: &mut Ui) {
        self.ensure_video_api();
        let l = self.settings.language;
        ui.heading(l.text("视频源", "Video sources"));
        preferences::form_row(ui, l.text("视频源", "Video source"), l, |ui| {
            egui::ComboBox::from_id_salt("settings-video-source")
                .selected_text(l.text("哔哩哔哩", "Bilibili"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.preferences_draft.video.source,
                        "bilibili".into(),
                        l.text("哔哩哔哩", "Bilibili"),
                    );
                });
        });
        ui.separator();
        let mut signout = false;
        let mut login = false;
        ui.horizontal(|ui| {
            if self.online_video.init.is_some()
                || self.online_video.qr_job.is_some()
                || self.online_video.save.is_some()
            {
                ui.add(egui::Spinner::new().size(16.0));
            }
            if let Some(account) = &self.online_video.account {
                ui.label(format!("{} · UID {}", account.uname, account.mid));
            } else if self.online_video.init.is_some() {
                ui.label(l.text("正在检查登录状态", "Checking sign-in status"));
            } else {
                ui.label(l.text("未登录", "Not signed in"));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.online_video.account.is_some() {
                    let response = ui.add_enabled(
                        self.online_video.save.is_none(),
                        egui::Button::new(l.text("退出登录", "Sign out")),
                    );
                    signout = if self.settings.sync.enabled && self.settings.sync.sync_keys {
                        response
                            .on_hover_text(l.text(
                                "同步设备也会在下次同步时退出",
                                "Other devices will sign out on their next sync",
                            ))
                            .clicked()
                    } else {
                        response.clicked()
                    };
                } else {
                    login = ui
                        .add_enabled(
                            self.online_video.api.is_some()
                                && self.online_video.save.is_none()
                                && self.online_video.qr_job.is_none(),
                            egui::Button::new(l.text("扫码登录", "Sign in with QR")),
                        )
                        .clicked();
                }
            });
        });
        if signout {
            self.video_sign_out();
        }
        if login && let Some(api) = self.online_video.api.clone() {
            self.online_video.auth_status.clear();
            self.online_video.qr = None;
            self.online_video.poll = None;
            self.online_video.poll_at = None;
            self.online_video.qr_job =
                Some(Job::spawn(move |_| async move { api.qr_code().await }));
        }
        if let Some((_, code, _)) = &self.online_video.qr {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(196.0, 196.0), Sense::hover());
                ui.painter().rect_filled(rect, 0, Color32::WHITE);
                let unit = rect.width() / (code.size() + 8) as f32;
                for y in 0..code.size() {
                    for x in 0..code.size() {
                        if code.get_module(x, y) {
                            ui.painter().rect_filled(
                                Rect::from_min_size(
                                    rect.min + vec2((x + 4) as f32 * unit, (y + 4) as f32 * unit),
                                    vec2(unit, unit),
                                ),
                                0,
                                Color32::BLACK,
                            );
                        }
                    }
                }
                ui.label(if self.online_video.auth_status.is_empty() {
                    l.text(
                        "用官方哔哩哔哩 App 扫码，\n并在手机上确认。",
                        "Scan with the official Bilibili app\nand confirm on your phone.",
                    )
                } else {
                    &self.online_video.auth_status
                });
            });
        }
        if self.online_video.qr.is_none() && !self.online_video.auth_status.is_empty() {
            ui.label(&self.online_video.auth_status);
        }
        ui.separator();
        let label = l.text("自动跳过片头片尾", "Auto-skip intro and outro");
        preferences::form_row(ui, label, l, |ui| {
            design::toggle(ui, &mut self.preferences_draft.video.skip, label);
        });
        let detection = &mut self.preferences_draft.video_skip_ai;
        let label = l.text("缺少标记时用 AI 识别", "Use AI when markers are missing");
        preferences::form_row(ui, label, l, |ui| {
            design::toggle(ui, &mut detection.enabled, label).on_hover_text(l.text(
                "向所选 AI 提供商发送前后各最多 5 分钟的低码率 AAC 音频",
                "Sends up to five minutes of low-bitrate AAC from each end to the selected AI provider",
            ));
        });
        if detection.enabled {
            preferences::form_row(
                ui,
                l.text("音频识别模型", "Audio analysis model"),
                l,
                |ui| {
                    providers::model_selector(
                        ui,
                        &mut detection.selected,
                        &self.preferences_draft.ai,
                        l,
                    );
                },
            );
            if self.preferences_draft.video.skip
                && let Some(status) = self.video_skip.ai_status_label(l)
            {
                ui.label(RichText::new(status).small().color(MUTED));
            }
        }
    }

    pub(super) fn online_video_contents(&mut self, ui: &mut Ui) {
        self.ensure_video_api();
        let l = self.settings.language;
        let mut search = false;
        let previous_kind = self.online_video.kind;
        let previous_source = self.settings.video.source.clone();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let dropdown_width = ((ui.available_width() - 120.0 - design::CONTROL_HEIGHT - 24.0)
                / 2.0)
                .clamp(80.0, 136.0);
            design::dropdown_ui(
                ui,
                "video_provider",
                dropdown_width,
                l.text("哔哩哔哩", "Bilibili"),
                |ui| {
                    design::menu_value(
                        ui,
                        &mut self.settings.video.source,
                        "bilibili".into(),
                        l.text("哔哩哔哩", "Bilibili"),
                    );
                },
            );
            let kind_label = match self.online_video.kind {
                SearchKind::All => l.text("全部", "All"),
                SearchKind::Video => l.text("视频", "Videos"),
                SearchKind::Uploader => l.text("UP 主", "Creators"),
            };
            design::dropdown_ui(ui, "video_search_kind", dropdown_width, kind_label, |ui| {
                for (kind, label) in [
                    (SearchKind::All, l.text("全部", "All")),
                    (SearchKind::Video, l.text("视频", "Videos")),
                    (SearchKind::Uploader, l.text("UP 主", "Creators")),
                ] {
                    design::menu_value(ui, &mut self.online_video.kind, kind, label);
                }
            });
            let input_width = (ui.available_width() - design::CONTROL_HEIGHT - 8.0).max(120.0);
            let response = design::search_field(
                ui,
                &mut self.online_video.keyword,
                input_width,
                if self.online_video.kind == SearchKind::Uploader {
                    l.text("UP主名称", "Creator name")
                } else {
                    l.text("关键词、BV号或视频链接", "Keywords, BV ID or video URL")
                },
            );
            search = ui
                .add_enabled_ui(
                    self.online_video.api.is_some() && self.online_video.init.is_none(),
                    |ui| {
                        design::primary_icon_button_loading(
                            ui,
                            icons::MAGNIFYING_GLASS,
                            l.text("搜索", "Search"),
                            self.online_video.busy(),
                        )
                    },
                )
                .inner
                .clicked()
                || response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        });
        if previous_source != self.settings.video.source {
            self.preferences_draft.video.source = self.settings.video.source.clone();
            if let Err(error) = self.settings.save() {
                self.error = Some(error.to_string());
            }
        }
        if previous_kind != self.online_video.kind {
            self.online_video.cancel_discovery();
            self.online_video.videos.clear();
            self.online_video.uploaders.clear();
            self.online_video.creator = None;
            self.online_video.detail = None;
            self.online_video.ready = None;
            self.online_video.has_more = false;
            self.online_video.status.clear();
        }
        if search
            || (previous_kind != self.online_video.kind
                && !self.online_video.keyword.trim().is_empty())
        {
            self.online_video.auto_play = false;
            self.online_video.resume = None;
            self.online_video.requested_page = 1;
            self.video_search(1);
        }
        if !self.online_video.status.is_empty() {
            ui.label(&self.online_video.status);
        }
        ui.add_space(16.0);
        if let Some(creator) = self.online_video.creator.clone() {
            let back_tip = if self.online_video.updates.return_to_updates {
                l.text("返回更新", "Back to updates")
            } else {
                l.text("返回搜索结果", "Back to results")
            };
            if design::back_button(ui, back_tip).clicked() {
                self.online_video.creator = None;
                self.online_video.uploads_job = None;
                if self.online_video.updates.return_to_updates {
                    self.workspace.video_tab = 2;
                    self.online_video.updates.return_to_updates = false;
                }
                self.online_video.status.clear();
                return;
            }
            ui.horizontal(|ui| {
                ui.heading(&creator.uname);
                let favorite = self.library.creator_favorite(creator.mid);
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::splat(design::CONTROL_HEIGHT), Sense::hover());
                if design::favorite_at(
                    ui,
                    ui.id().with(("creator-favorite", creator.mid)),
                    rect,
                    favorite,
                )
                .on_hover_text(if favorite {
                    l.text("取消收藏UP主", "Remove creator from favorites")
                } else {
                    l.text("收藏UP主", "Favorite creator")
                })
                .clicked()
                {
                    self.toggle_creator_favorite(&creator);
                }
            });
        }
        let show_more = if self.online_video.creator.is_some() {
            self.online_video.uploads_more || !self.online_video.status.is_empty()
        } else {
            self.online_video.has_more
        };
        let favorites = self.favorite_creator_ids();
        let action = design::scroll()
            .max_height((ui.available_height() - if show_more { 48.0 } else { 0.0 }).max(120.0))
            .show(ui, |ui| {
                cards::results(ui, &mut self.online_video, l, &favorites)
            })
            .inner;
        match action {
            Some(cards::Action::Creator(creator)) => self.open_bilibili_creator(creator),
            Some(cards::Action::FavoriteCreator(creator)) => self.toggle_creator_favorite(&creator),
            Some(cards::Action::MoreCreators) => {
                self.online_video.kind = SearchKind::Uploader;
                self.video_search(1);
            }
            Some(cards::Action::Video(id)) => {
                if let Some(api) = self.online_video.api.clone() {
                    let title = self
                        .online_video
                        .videos
                        .iter()
                        .chain(&self.online_video.uploads)
                        .find(|video| video.bvid == id)
                        .map(|v| v.title.clone())
                        .unwrap_or_else(|| id.clone());
                    let job = Job::spawn(move |_| async move { api.detail(&id).await });
                    self.begin_bilibili_playback(job, 1, None, title);
                }
            }
            None => {}
        }
        if let Some(creator) = self.online_video.creator.clone() {
            if self.online_video.uploads_job.is_none()
                && (self.online_video.uploads_more || !self.online_video.status.is_empty())
                && ui
                    .button(if self.online_video.uploads_more {
                        l.text("加载更多投稿", "More uploads")
                    } else {
                        l.text("重试获取投稿", "Retry loading uploads")
                    })
                    .clicked()
            {
                let page = if self.online_video.uploads_more {
                    self.online_video.uploads_page + 1
                } else {
                    self.online_video.uploads_page.max(1)
                };
                self.creator_uploads(creator, page);
            }
        } else if self.online_video.has_more
            && self.online_video.search.is_none()
            && ui.button(l.text("加载更多", "Load more")).clicked()
        {
            self.video_search(self.online_video.page + 1);
        }
    }
}

#[cfg(test)]
mod tests;
