//! This module provides a mock implementation of the [`ApiClient`] trait.
//!
//! `MockApi` is used in tests to simulate responses from the Weibo API without
//! making actual network requests. It wraps `weibosdk_rs::mock::MockClient`
//! to provide predefined responses for specific API calls, allowing for
//! predictable and isolated testing of application logic that depends on API interactions.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use url::Url;
use weibosdk_rs::{api_client::ApiClient as SdkApiClient, mock::MockClient};

use crate::{
    api::{
        ApiClient, ApiClientImpl, ContainerType, EmojiUpdateApi, FavoritesApi, ProfileStatusesApi,
        StatusesShowApi,
    },
    error::{Error, Result},
    models::post::Post,
};

/// A mock implementation of the [`ApiClient`] trait.
///
/// This struct allows tests to control the responses of Weibo API calls.
#[derive(Clone)]
pub struct MockApi {
    client: ApiClientImpl<MockClient>,
}

impl MockApi {
    /// Creates a new `MockApi` instance.
    ///
    /// # Arguments
    /// * `client` - The `weibosdk_rs::mock::MockClient` to use for setting up mock responses.
    pub fn new(client: MockClient) -> Self {
        Self {
            client: ApiClientImpl::new(SdkApiClient::from_session(client, Default::default())),
        }
    }
}

#[async_trait]
impl EmojiUpdateApi for MockApi {
    /// Mocks the `emoji_update` API call.
    ///
    /// The response can be configured on the underlying `weibosdk_rs::mock::MockClient`.
    async fn emoji_update(&self) -> Result<HashMap<String, Url>> {
        self.client.emoji_update().await
    }
}

#[async_trait]
impl FavoritesApi for MockApi {
    /// Mocks the `favorites` API call.
    ///
    /// # Arguments
    /// * `page` - The page number of favorites to retrieve.
    /// * `count` - The number of favorites to retrieve per page.
    async fn favorites(&self, page: u32, count: u32) -> Result<Vec<Post>> {
        self.client.favorites(page, count).await
    }

    /// Mocks the `favorites_destroy` API call.
    ///
    /// # Arguments
    /// * `id` - The ID of the post to unfavorite.
    async fn favorites_destroy(&self, id: i64) -> Result<()> {
        self.client.favorites_destroy(id).await
    }
}

#[async_trait]
impl StatusesShowApi for MockApi {
    /// Mocks the `statuses_show` API call.
    ///
    /// # Arguments
    /// * `id` - The ID of the status to retrieve.
    async fn statuses_show(&self, id: i64) -> Result<Post> {
        self.client.statuses_show(id).await
    }
}

#[async_trait]
impl ProfileStatusesApi for MockApi {
    /// Mocks the `profile_statuses` API call.
    ///
    /// # Arguments
    /// * `uid` - The user ID.
    /// * `page` - The page number of statuses to retrieve.
    /// * `container_type` - The type of content to filter by (e.g., original, pictures).
    /// * `count` - The number of statuses to retrieve per page.
    async fn profile_statuses(
        &self,
        uid: i64,
        page: u32,
        container_type: ContainerType,
        count: u32,
    ) -> Result<Vec<Post>> {
        self.client
            .profile_statuses(uid, page, container_type, count)
            .await
    }
}

#[async_trait]
impl ApiClient for MockApi {}

/// A recorded API call made through [`ScriptedApi`].
#[derive(Debug, Clone, PartialEq)]
pub enum ApiCall {
    EmojiUpdate,
    Favorites {
        page: u32,
        count: u32,
    },
    FavoritesDestroy {
        id: i64,
    },
    StatusesShow {
        id: i64,
    },
    ProfileStatuses {
        uid: i64,
        page: u32,
        container_type: ContainerType,
        count: u32,
    },
}

type ScriptedResult<T> = std::result::Result<T, String>;

#[derive(Debug, Default)]
struct ScriptedState {
    calls: Vec<ApiCall>,
    emoji_update: Option<ScriptedResult<HashMap<String, Url>>>,
    favorites: HashMap<u32, ScriptedResult<Vec<Post>>>,
    favorites_destroy: HashMap<i64, ScriptedResult<()>>,
    statuses_show: HashMap<i64, ScriptedResult<Post>>,
    profile_statuses: HashMap<(i64, u32), ScriptedResult<Vec<Post>>>,
}

/// An in-memory scripted [`ApiClient`] for offline task tests.
///
/// Responses are keyed by the request identity (page / id / uid+page),
/// can be either data or an injected error, and every call is recorded so
/// tests can assert pagination, container type and short-circuit behaviour.
#[derive(Debug, Clone, Default)]
pub struct ScriptedApi {
    state: Arc<Mutex<ScriptedState>>,
}

impl ScriptedApi {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_emoji_update(&self, response: ScriptedResult<HashMap<String, Url>>) {
        self.state.lock().unwrap().emoji_update = Some(response);
    }

    pub fn script_favorites_ok(&self, page: u32, posts: Vec<Post>) {
        self.state.lock().unwrap().favorites.insert(page, Ok(posts));
    }

    pub fn script_favorites_err(&self, page: u32, message: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .favorites
            .insert(page, Err(message.into()));
    }

    pub fn script_favorites_destroy_ok(&self, id: i64) {
        self.state
            .lock()
            .unwrap()
            .favorites_destroy
            .insert(id, Ok(()));
    }

    pub fn script_favorites_destroy_err(&self, id: i64, message: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .favorites_destroy
            .insert(id, Err(message.into()));
    }

    pub fn script_statuses_show_ok(&self, id: i64, post: Post) {
        self.state
            .lock()
            .unwrap()
            .statuses_show
            .insert(id, Ok(post));
    }

    pub fn script_statuses_show_err(&self, id: i64, message: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .statuses_show
            .insert(id, Err(message.into()));
    }

    pub fn script_profile_statuses_ok(&self, uid: i64, page: u32, posts: Vec<Post>) {
        self.state
            .lock()
            .unwrap()
            .profile_statuses
            .insert((uid, page), Ok(posts));
    }

    pub fn script_profile_statuses_err(&self, uid: i64, page: u32, message: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .profile_statuses
            .insert((uid, page), Err(message.into()));
    }

    pub fn calls(&self) -> Vec<ApiCall> {
        self.state.lock().unwrap().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.state.lock().unwrap().calls.clear();
    }
}

fn scripted_error(what: &str) -> Error {
    Error::InconsistentTask(format!("scripted api: no response for {what}"))
}

fn into_result<T>(response: ScriptedResult<T>) -> Result<T> {
    response.map_err(Error::InconsistentTask)
}

#[async_trait]
impl EmojiUpdateApi for ScriptedApi {
    async fn emoji_update(&self) -> Result<HashMap<String, Url>> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(ApiCall::EmojiUpdate);
        match state.emoji_update.clone() {
            Some(response) => into_result(response),
            None => Ok(HashMap::new()),
        }
    }
}

#[async_trait]
impl FavoritesApi for ScriptedApi {
    async fn favorites(&self, page: u32, count: u32) -> Result<Vec<Post>> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(ApiCall::Favorites { page, count });
        match state.favorites.get(&page).cloned() {
            Some(response) => into_result(response),
            None => Err(scripted_error(&format!("favorites page {page}"))),
        }
    }

    async fn favorites_destroy(&self, id: i64) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(ApiCall::FavoritesDestroy { id });
        match state.favorites_destroy.get(&id).cloned() {
            Some(response) => into_result(response),
            None => Err(scripted_error(&format!("favorites_destroy {id}"))),
        }
    }
}

#[async_trait]
impl StatusesShowApi for ScriptedApi {
    async fn statuses_show(&self, id: i64) -> Result<Post> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(ApiCall::StatusesShow { id });
        match state.statuses_show.get(&id).cloned() {
            Some(response) => into_result(response),
            None => Err(scripted_error(&format!("statuses_show {id}"))),
        }
    }
}

#[async_trait]
impl ProfileStatusesApi for ScriptedApi {
    async fn profile_statuses(
        &self,
        uid: i64,
        page: u32,
        container_type: ContainerType,
        count: u32,
    ) -> Result<Vec<Post>> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(ApiCall::ProfileStatuses {
            uid,
            page,
            container_type,
            count,
        });
        match state.profile_statuses.get(&(uid, page)).cloned() {
            Some(response) => into_result(response),
            None => Err(scripted_error(&format!(
                "profile_statuses uid {uid} page {page}"
            ))),
        }
    }
}

#[async_trait]
impl ApiClient for ScriptedApi {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn get_test_data_path(file_name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/")
            .join(file_name)
    }

    fn create_logged_in_api() -> (MockClient, MockApi) {
        let mock_client = MockClient::new();
        let api = MockApi::new(mock_client.clone());
        (mock_client, api)
    }

    #[tokio::test]
    async fn test_emoji_update() {
        let (mock_client, api) = create_logged_in_api();
        mock_client
            .set_emoji_update_response_from_file(&get_test_data_path("emoji.json"))
            .unwrap();
        mock_client
            .set_web_emoticon_response_from_file(&get_test_data_path("web_emoji.json"))
            .unwrap();
        let result = api.emoji_update().await.unwrap();
        assert!(!result.is_empty());
    }

    #[tokio::test]
    async fn test_favorites() {
        let (mock_client, api) = create_logged_in_api();
        mock_client
            .set_favorites_response_from_file(&get_test_data_path("favorites.json"))
            .unwrap();
        let result = api.favorites(1, 20).await.unwrap();
        assert!(!result.is_empty());
    }

    #[tokio::test]
    async fn test_favorites_destroy() {
        let (mock_client, api) = create_logged_in_api();
        mock_client.set_favorites_destroy_response_from_str("{}");
        api.favorites_destroy(123).await.unwrap();
    }

    #[tokio::test]
    async fn test_get_statuses_show() {
        let (mock_client, api) = create_logged_in_api();
        mock_client
            .set_statuses_show_response_from_file(&get_test_data_path("statuses_show.json"))
            .unwrap();
        let _ = api.statuses_show(123).await.unwrap();
    }

    #[tokio::test]
    async fn test_profile_statuses() {
        let (mock_client, api) = create_logged_in_api();
        mock_client
            .set_profile_statuses_response_from_file(&get_test_data_path("profile_statuses.json"))
            .unwrap();
        let result = api
            .profile_statuses(1786055427, 1, Default::default(), 20)
            .await
            .unwrap();
        assert!(!result.is_empty());
    }
}
