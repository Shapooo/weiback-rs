//! This module is responsible for generating static HTML pages from locally stored Weibo posts.
//!
//! It leverages the `tera` templating engine to render post data into a user-friendly
//! HTML format, complete with embedded images and proper linking. It also prepares
//! associated image files for export alongside the HTML.

pub mod view_model;

use std::sync::Arc;

use futures::stream::{self, StreamExt};
use lazy_static::lazy_static;
use tera::{Context, Tera};
use tracing::{debug, error, info, warn};

use crate::api::EmojiUpdateApi;
use crate::core::task::TaskContext;
use crate::emoji_map::EmojiMap;
use crate::error::Result;
use crate::exporter::{HTMLPage, PictureExport};
use crate::models::{PictureDefinition, PictureMeta, Post};
use crate::storage::Storage;
use crate::utils::{extract_all_pic_metas, make_resource_dir_name, pic_url_to_filename};
use view_model::PostView;

lazy_static! {
    /// Global instance of the Tera templating engine, pre-loaded with HTML templates.
    pub static ref TEMPLATES: Tera = {
        let mut tera = Tera::default();
        tera.add_raw_template("page.html", include_str!("../templates/page.html"))
            .unwrap();
        tera.add_raw_template("posts.html", include_str!("../templates/posts.html"))
            .unwrap();
        tera.add_raw_template("page_static.html", include_str!("../templates/page_static.html"))
            .unwrap();
        tera.add_raw_template("posts_static.html", include_str!("../templates/posts_static.html"))
            .unwrap();
        tera.autoescape_on(Vec::<&str>::new());
        tera
    };
}

/// A service responsible for generating HTML content from posts and preparing associated media for export.
#[derive(Debug, Clone)]
pub struct HTMLGenerator<E: EmojiUpdateApi, S: Storage> {
    storage: S,
    emoji_map: EmojiMap<E>,
}

impl<E: EmojiUpdateApi, S: Storage> HTMLGenerator<E, S> {
    /// Creates a new `HTMLGenerator` instance.
    ///
    /// # Arguments
    /// * `emoji_map` - An `EmojiMap` to resolve emoji text to image URLs for rendering.
    /// * `storage` - An implementation of `Storage` to retrieve local picture paths.
    pub fn new(emoji_map: EmojiMap<E>, storage: S) -> Self {
        Self { storage, emoji_map }
    }

    /// Generates the HTML content for a list of posts.
    ///
    /// This method renders the `posts.html` template for the given posts and then
    /// wraps it into the `page.html` layout.
    ///
    /// # Arguments
    /// * `posts` - The list of posts to render.
    /// * `page_name` - The base name for the generated page (used for resource folder).
    /// * `pic_quality` - The desired picture definition to use for images in the HTML.
    /// * `static_html` - If true, uses static templates without JavaScript interactions.
    ///
    /// # Returns
    /// A `Result` containing the rendered HTML string.
    async fn generate_page(
        &self,
        posts: Vec<Post>,
        page_name: &str,
        pic_quality: PictureDefinition,
        static_html: bool,
    ) -> Result<String> {
        let emoji_map = self.emoji_map.get_or_try_init().await.ok();
        info!("Generating page for {} posts", posts.len());
        let pic_folder = make_resource_dir_name(page_name);
        let post_views: Vec<PostView> = posts
            .into_iter()
            .map(|p| PostView::from_post(p, &pic_folder, pic_quality, emoji_map))
            .collect::<Result<Vec<_>>>()?;

        let mut posts_context = Context::new();
        posts_context.insert("posts", &post_views);

        let (posts_template, page_template) = if static_html {
            ("posts_static.html", "page_static.html")
        } else {
            ("posts.html", "page.html")
        };

        let posts_html = TEMPLATES
            .render(posts_template, &posts_context)
            .inspect_err(|e| {
                error!("render posts template '{}' failed: {e}", posts_template);
            })?;

        let mut page_context = Context::new();
        page_context.insert("html", &posts_html);
        let html = TEMPLATES
            .render(page_template, &page_context)
            .inspect_err(|e| {
                error!("render page template '{}' failed: {e}", page_template);
            })?;
        info!("Successfully generated page");
        Ok(html)
    }

    /// Generates the full HTML page content and identifies all pictures that need to be exported.
    ///
    /// This is the main public method for generating exportable HTML.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `posts` - The posts to include in the HTML.
    /// * `page_name` - The base name for the HTML file and its associated resource folder.
    ///
    /// # Returns
    /// A `Result` containing an `HTMLPage` struct, which includes the HTML content
    /// and a list of `PictureExport` information.
    pub async fn generate_html(
        &self,
        ctx: Arc<TaskContext>,
        posts: Vec<Post>,
        page_name: &str,
    ) -> Result<HTMLPage> {
        info!("Generating HTML for {} posts.", posts.len());
        let pic_quality = ctx.settings.picture_definition;
        let emoji_map = self.emoji_map.get_or_try_init().await.ok();
        debug!("Using picture quality: {pic_quality:?}");
        let pic_metas = extract_all_pic_metas(&posts, pic_quality, emoji_map);
        info!(
            "Found {} unique pictures for HTML generation.",
            pic_metas.len()
        );
        let pic_futures = pic_metas
            .into_iter()
            .map(|m| self.get_picture_export_info(ctx.clone(), m));
        let pictures_to_export: Vec<PictureExport> = stream::iter(pic_futures)
            .buffer_unordered(8)
            .filter_map(|result| async move {
                match result {
                    Ok(Some(info)) => Some(info),
                    Ok(None) => None,
                    Err(e) => {
                        warn!("Failed to get picture export info: {}", e);
                        None
                    }
                }
            })
            .collect()
            .await;
        debug!(
            "Found {} pictures to export from local storage.",
            pictures_to_export.len()
        );
        let content = self
            .generate_page(posts, page_name, pic_quality, ctx.settings.static_html)
            .await?;
        info!("HTML content generated successfully.");
        Ok(HTMLPage {
            html: content,
            pictures_to_export,
        })
    }

    /// Retrieves the necessary information to export a picture from local storage.
    ///
    /// This involves getting the physical path of the image and determining its target filename.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `pic_meta` - Metadata about the picture to export.
    ///
    /// # Returns
    /// A `Result` containing `Some(PictureExport)` if the picture is found, or `None` if not.
    async fn get_picture_export_info(
        &self,
        ctx: Arc<TaskContext>,
        pic_meta: PictureMeta,
    ) -> Result<Option<PictureExport>> {
        let url = pic_meta.url();
        if let Some(source_path) = self
            .storage
            .get_picture_path(ctx.storage_paths(), url)
            .await?
        {
            let target_file_name = pic_url_to_filename(url).inspect_err(|e| {
                error!("get picture filename for url {} failed: {e}", url);
            })?;
            Ok(Some(PictureExport {
                source_path,
                target_file_name,
            }))
        } else {
            warn!("Picture path not found in storage for url: {}", url);
            Ok(None)
        }
    }
}

#[cfg(test)]
mod local_tests {
    use std::path::Path;

    use weibosdk_rs::mock::MockClient;

    use super::*;
    use crate::{
        api::{FavoritesApi, ProfileStatusesApi},
        mock::MockApi,
        storage::{StorageImpl, database},
    };

    async fn create_test_storage() -> StorageImpl {
        let db_pool = database::create_db_pool_with_url(":memory:").await.unwrap();
        StorageImpl::new(db_pool)
    }

    fn create_mock_client() -> MockClient {
        MockClient::new()
    }

    fn create_mock_api(client: &MockClient) -> MockApi {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        client
            .set_favorites_response_from_file(
                manifest_dir.join("tests/data/favorites.json").as_path(),
            )
            .unwrap();
        client
            .set_profile_statuses_response_from_file(
                manifest_dir
                    .join("tests/data/profile_statuses.json")
                    .as_path(),
            )
            .unwrap();
        client
            .set_emoji_update_response_from_file(
                manifest_dir.join("tests/data/emoji.json").as_path(),
            )
            .unwrap();
        client
            .set_web_emoticon_response_from_file(
                manifest_dir.join("tests/data/web_emoji.json").as_path(),
            )
            .unwrap();
        MockApi::new(client.clone())
    }

    async fn create_generator(api: &MockApi) -> HTMLGenerator<MockApi, StorageImpl> {
        let storage = create_test_storage().await;
        let emoji_map = EmojiMap::new(api.clone());
        HTMLGenerator::new(emoji_map, storage)
    }

    async fn create_posts(api: &MockApi) -> Vec<Post> {
        let mut posts = api.favorites(0, 20).await.unwrap();
        posts.extend(
            api.profile_statuses(1786055427, 0, Default::default(), 20)
                .await
                .unwrap(),
        );
        posts
    }

    #[tokio::test]
    async fn test_generate_page() {
        let client = create_mock_client();
        let api = create_mock_api(&client);
        let posts = create_posts(&api).await;
        let generator = create_generator(&api).await;
        let definition = PictureDefinition::Original;
        generator
            .generate_page(posts, "test_page", definition, false)
            .await
            .unwrap();
    }
}
